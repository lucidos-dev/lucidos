//! Copies from a source store into the owner's checkout, which agents write.
//!
//! INVARIANT: Nothing here hard links. An agent could change a file of the
//! store through a link that it can write.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use lucidos_core::engine::worktree_provision::{
    has_install_marker, member_node_modules_installed, new_staging_folder, place_tree, run_setup,
    CopyWay, NPM_WORKSPACE_MEMBERS,
};
use lucidos_store::core::agent_sandbox::Sandbox;
use lucidos_store::core::worktree_pin::pin_worktree_entry;

const NODE_MODULES: &str = "node_modules";
/// The steps of `scripts/lib/codegen.sh`, each with a folder in its cache.
const CODEGEN_STEPS: &[&str] = &["wire", "engine"];
const UNPACK_TIMEOUT: Duration = Duration::from_secs(600);

const CLONE_FLAGS: &str = if cfg!(target_os = "macos") {
    "-ac"
} else {
    "-a --reflink=auto"
};
const COPIES: &[CopyWay] = &[(CLONE_FLAGS, "cloned"), ("-a", "copied")];

/// `$1` is the folder to replace. The staging folder has a fixed name, so one
/// that a killed run left is removed.
const UNPACK_FOLDER: &str = r#"set -e
staging="$(git rev-parse --git-common-dir)/lucidos-unpack"
rm -rf "$staging"
trap 'rm -rf "$staging"' EXIT
mkdir "$staging"
tar -xf - -C "$staging"
mkdir -p "$(dirname "$1")"
rm -rf "$1"
mv "$staging/${1##*/}" "$1"
"#;

/// `$1` is the step and `$2` the fingerprint.
const UNPACK_RENDERING: &str = r#"set -e
cache="$(git rev-parse --git-common-dir)/lucidos-codegen/$1"
mkdir -p "$cache"
staging="$(mktemp -d "$cache/.rendering.XXXXXX")"
trap 'rm -rf "$staging"' EXIT
tar -xf - -C "$staging"
[ -d "$cache/$2" ] || mv "$staging/$2" "$cache/$2"
touch "$cache/$2"
"#;

/// Replace the checkout's installed dependencies with a copy of those in
/// `from`. `staging` is a folder that no agent can write.
pub(crate) async fn copy_node_modules(
    from: &Path,
    checkout: &Path,
    staging: &Path,
    sandbox: Option<&Sandbox>,
) -> Result<(), String> {
    if !has_install_marker(&from.join(NODE_MODULES)).await {
        return Err(format!("{} has no install", from.display()));
    }
    copy_folder(from, checkout, Path::new(NODE_MODULES), staging, sandbox).await?;
    for member in NPM_WORKSPACE_MEMBERS {
        let rel = Path::new(member).join(NODE_MODULES);
        if member_node_modules_installed(&from.join(&rel)).await {
            copy_folder(from, checkout, &rel, staging, sandbox).await?;
        } else if member_node_modules_installed(&checkout.join(&rel)).await {
            pin_worktree_entry(checkout, checkout, &rel)
                .and_then(|stale| stale.remove_all())
                .map_err(|e| format!("could not remove {}: {e}", rel.display()))?;
        }
    }
    Ok(())
}

async fn copy_folder(
    from: &Path,
    checkout: &Path,
    rel: &Path,
    staging: &Path,
    sandbox: Option<&Sandbox>,
) -> Result<(), String> {
    let failed = |e: String| format!("could not copy {}: {e}", rel.display());
    let one_disk = on_one_disk(staging, checkout).map_err(|e| failed(e.to_string()))?;
    let (from, staging) = (from.join(rel), staging.to_owned());
    if one_disk {
        let (checkout, rel) = (checkout.to_owned(), rel.to_owned());
        return blocking(move || {
            let to = pin_worktree_entry(&checkout, &checkout, &rel)?;
            place_tree(&staging, &from, &to, COPIES).map(drop)
        })
        .await
        .map_err(failed);
    }
    let sandbox = sandbox.ok_or_else(|| failed("this machine applies no agent sandbox".into()))?;
    unpack(
        sandbox,
        checkout,
        &staging,
        &from,
        UNPACK_FOLDER,
        &[rel.as_os_str()],
    )
    .await
    .map_err(failed)
}

/// A rename cannot leave its disk.
fn on_one_disk(a: &Path, b: &Path) -> io::Result<bool> {
    std::fs::create_dir_all(a)?;
    Ok(a.metadata()?.dev() == b.metadata()?.dev())
}

/// Put the newest rendering of each step from the codegen cache `from` into the
/// checkout's own cache.
pub(crate) async fn copy_codegen_cache(
    from: &Path,
    checkout: &Path,
    staging: &Path,
    sandbox: &Sandbox,
) -> Result<(), String> {
    for step in CODEGEN_STEPS {
        let failed = |e: String| format!("could not copy the {step} rendering: {e}");
        let Some(newest) = newest_rendering(&from.join(step)).map_err(|e| failed(e.to_string()))?
        else {
            continue;
        };
        let fingerprint = newest.file_name().unwrap_or_default().to_owned();
        let args = [OsStr::new(step), &fingerprint];
        unpack(sandbox, checkout, staging, &newest, UNPACK_RENDERING, &args)
            .await
            .map_err(failed)?;
    }
    Ok(())
}

fn newest_rendering(cache: &Path) -> io::Result<Option<PathBuf>> {
    let entries = match std::fs::read_dir(cache) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        entries => entries?,
    };
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    for entry in entries {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let found = (entry.metadata()?.modified()?, entry.path());
        newest = newest.max(Some(found));
    }
    Ok(newest.map(|(_, path)| path))
}

/// Pack `folder` outside the sandbox, which hides the store, and unpack it
/// with `script` inside, where a planted link leads nowhere new.
async fn unpack(
    sandbox: &Sandbox,
    checkout: &Path,
    staging: &Path,
    folder: &Path,
    script: &str,
    args: &[&OsStr],
) -> Result<(), String> {
    let (staging, folder) = (staging.to_owned(), folder.to_owned());
    let archive = blocking(move || pack(&folder, &staging)).await?;
    let args = [&["-c", script, "sh"].map(OsStr::new), args].concat();
    let out = run_setup(
        sandbox,
        "sh",
        &args,
        checkout,
        archive.into(),
        UNPACK_TIMEOUT,
    )
    .await?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
}

/// The archive has no name any more once this returns.
fn pack(folder: &Path, staging: &Path) -> io::Result<File> {
    let (Some(parent), Some(name)) = (folder.parent(), folder.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let scratch = new_staging_folder(staging)?;
    let archive = scratch.path().join("tree.tar");
    let out = lucidos_home::programs::system("tar")?
        .env("COPYFILE_DISABLE", "1")
        .arg("-cf")
        .arg(&archive)
        .arg("-C")
        .args([parent.as_os_str(), name])
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(io::Error::other(why));
    }
    File::open(archive)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[cfg(test)]
#[path = "checkout_copy_tests.rs"]
mod tests;
