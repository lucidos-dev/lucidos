//! `lucidos-source-store`: what the launch scripts ask of a source store.
//! `scripts/lib/source_store.sh` is its only caller.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use lucidos_home::source_builds::STORES_DIR;
use lucidos_source_store::launch::{Launch, Owner, Prepared};
use lucidos_source_store::{OfflineCheckout, SourceStore};

const USAGE: &str = "usage: lucidos-source-store prepare <checkout> [--yes] [--cli <lucidos>]\n\
       lucidos-source-store advance <checkout> [--lock-held]\n\
       lucidos-source-store advance-frontend <checkout> --lock-held\n\
       lucidos-source-store target <checkout>";

type Failure = Box<dyn std::error::Error + Send + Sync>;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("ERROR: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: &[String]) -> Result<ExitCode, Failure> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["prepare", checkout, rest @ ..] => prepare(Path::new(checkout), rest).await,
        ["advance", checkout, rest @ ..] => advance(Path::new(checkout), rest).await,
        ["advance-frontend", checkout, "--lock-held"] => {
            println!("{}", open(checkout)?.advance_frontend_tree().await?);
            Ok(ExitCode::SUCCESS)
        }
        ["target", checkout] => {
            println!("{}", open(checkout)?.record()?.build_target());
            Ok(ExitCode::SUCCESS)
        }
        _ => Err(USAGE.into()),
    }
}

fn open(checkout: impl AsRef<Path>) -> Result<SourceStore, Failure> {
    let checkout = checkout.as_ref();
    let store = SourceStore::open(checkout)?;
    Ok(store.ok_or_else(|| format!("{} has no source store yet", checkout.display()))?)
}

async fn prepare(checkout: &Path, options: &[&str]) -> Result<ExitCode, Failure> {
    let (mut yes, mut cli) = (false, None);
    let mut options = options.iter();
    while let Some(option) = options.next() {
        match *option {
            "--yes" => yes = true,
            "--cli" => cli = Some(PathBuf::from(options.next().ok_or(USAGE)?)),
            _ => return Err(USAGE.into()),
        }
    }
    let stores = lucidos_home::ensure_private_entry(STORES_DIR)?;
    let checkout = checkout.canonicalize()?;
    let launch = Launch {
        stores: &stores,
        checkout_path: &checkout,
        git: &OfflineCheckout(checkout.clone()),
        cli: cli.as_deref(),
    };
    Ok(match launch.prepare(&Terminal { yes }).await? {
        Prepared::Ready => ExitCode::SUCCESS,
        Prepared::Declined => {
            println!("Nothing was built or changed.");
            ExitCode::FAILURE
        }
        Prepared::NobodyToAsk => {
            println!("ERROR: this launch needs your answer, so run it in a terminal.");
            ExitCode::FAILURE
        }
    })
}

async fn advance(checkout: &Path, options: &[&str]) -> Result<ExitCode, Failure> {
    let store = open(checkout)?;
    let _held = match options {
        [] => Some(store.lock_tree().await?),
        ["--lock-held"] => None,
        _ => return Err(USAGE.into()),
    };
    println!("{}", store.advance_build_tree().await?);
    Ok(ExitCode::SUCCESS)
}

/// INVARIANT: The question goes to the terminal itself. Standard input can be
/// a pipe, as in `curl … | sh`, and its text is no answer.
struct Terminal {
    yes: bool,
}

impl Owner for Terminal {
    fn tell(&self, text: &str) {
        println!("{text}");
    }

    fn accepts(&self, question: &str) -> Option<bool> {
        if self.yes {
            return Some(true);
        }
        let open = |write: bool| {
            std::fs::OpenOptions::new()
                .read(!write)
                .write(write)
                .open("/dev/tty")
        };
        let mut terminal = open(true).ok()?;
        write!(terminal, "{question} [y/N] ").ok()?;
        let mut answer = String::new();
        BufReader::new(open(false).ok()?)
            .read_line(&mut answer)
            .ok()?;
        Some(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
    }
}
