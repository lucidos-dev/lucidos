//! A launch from the owner's terminal: capture the checkout, ask, and make the
//! answer the *build target*.

use std::path::Path;

use crate::capture::{commit_named, printable, Candidate, ReviewCommit};
use crate::git::QUICK;
use crate::{Checkout, CheckoutGit, SourceStore, Standing, StoreError};

/// How many entries of one list the question shows.
const LISTED: usize = 20;

/// The person at the terminal.
pub trait Owner {
    fn tell(&self, text: &str);
    /// `None` when nobody can answer here.
    fn accepts(&self, question: &str) -> Option<bool>;
}

/// The checkout to launch from.
pub struct Launch<'a> {
    pub stores: &'a Path,
    pub checkout_path: &'a Path,
    pub git: &'a dyn CheckoutGit,
    /// A `lucidos` CLI that agents cannot write, for the merge drivers.
    pub cli: Option<&'a Path>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Prepared {
    /// The build target is what the owner's checkout held.
    Ready,
    Declined,
    /// The launch needs an answer, and nobody is there to give one.
    NobodyToAsk,
}

impl Launch<'_> {
    pub async fn prepare(&self, owner: &dyn Owner) -> Result<Prepared, StoreError> {
        let address = self.origin_address().await?;
        let existing = SourceStore::open_in(self.stores, self.checkout_path)?;
        let store = match &existing {
            Some(store) => store.clone(),
            None => SourceStore::begin_in(self.stores, self.checkout_path, self.git).await?,
        };
        let known = match &existing {
            Some(store) => {
                self.settle(store, address.as_deref(), owner).await;
                Some(store.record()?.trusted_main)
            }
            None => commit_named(self.git, "refs/remotes/origin/main").await?,
        };
        let record = existing.as_ref().map(SourceStore::record).transpose()?;
        let origin = record.as_ref().and_then(|record| record.origin.as_ref());
        let candidate = store
            .capture(self.checkout_path, self.git, known.as_deref())
            .await?;
        let new_address = address
            .as_deref()
            .filter(|address| origin.is_none_or(|known| known.url != *address));
        let accepted_before = record
            .as_ref()
            .is_some_and(|record| record.candidate.as_ref() == Some(&candidate.commit));

        let unreviewed = candidate.needs_review() && !accepted_before;
        if existing.is_none() || new_address.is_some() || unreviewed {
            let question = Question {
                checkout: self.checkout_path,
                candidate: &candidate,
                first: existing.is_none(),
                known: known.as_deref(),
                new_address,
                old_address: origin.map(|known| known.url.as_str()),
            };
            owner.tell(&question.text());
            if let Some(refused) = refusal(owner) {
                return Ok(refused);
            }
        }

        let unreached = address
            .as_deref()
            .filter(|address| !origin.is_some_and(|known| known.reached && known.url == *address));
        let mut follow = None;
        if let Some(address) = unreached {
            let fetched = store.fetch_first(address).await;
            follow = Some((address, fetched.is_ok()));
            match fetched {
                Ok(tip) if existing.is_none() => {
                    let hidden = self.not_listed(&store, &candidate, &tip).await?;
                    if !hidden.is_empty() {
                        let mut lines = Vec::new();
                        section(&mut lines, "Origin does not have these commits", &hidden);
                        owner.tell(&lines.join("\n"));
                        if let Some(refused) = refusal(owner) {
                            return Ok(refused);
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => owner.tell(&format!(
                    "Lucidos could not check {} directly: {}\n\
                     New commits from there will wait for you before a build.",
                    printable(address),
                    printable(&e.to_string())
                )),
            }
        }
        self.accept(&store, &candidate).await?;
        if let Some((address, reached)) = follow {
            store.follow_origin(address, reached).await?;
        }
        Ok(Prepared::Ready)
    }

    /// INVARIANT: The first question relies on the checkout's own record of
    /// origin, which an agent can write. Origin itself says what that left out.
    async fn not_listed(
        &self,
        store: &SourceStore,
        candidate: &Candidate,
        origin_main: &str,
    ) -> Result<Vec<String>, StoreError> {
        let mut commits = store
            .commits_since(Some(origin_main), &candidate.head)
            .await?;
        commits.retain(|commit| !candidate.commits.contains(commit));
        Ok(commits.iter().map(describe).collect())
    }

    /// Trust what can be proven first, so the owner is asked only about the rest.
    async fn settle(&self, store: &SourceStore, address: Option<&str>, owner: &dyn Owner) {
        let settled = async {
            let Some(main) = commit_named(self.git, "refs/heads/main").await? else {
                return Ok(Standing::Trusted);
            };
            store
                .settle(&Checkout {
                    git: self.git,
                    main: &main,
                    origin: address,
                    cli: self.cli,
                })
                .await
        };
        if let Err(e) = settled.await {
            owner.tell(&format!(
                "Lucidos could not check main by itself: {}",
                printable(&e.to_string())
            ));
        }
    }

    async fn accept(&self, store: &SourceStore, candidate: &Candidate) -> Result<(), StoreError> {
        let main = candidate.main.as_deref().unwrap_or(&candidate.head);
        store.finish(self.git, main).await?;
        if candidate.main.is_some() && store.record()?.trusted_main != main {
            store.confirm(self.git, main).await?;
        }
        store.accept_candidate(self.git, &candidate.commit).await
    }

    async fn origin_address(&self) -> Result<Option<String>, StoreError> {
        let out = self
            .git
            .git(&["remote", "get-url", "origin"], None, None, QUICK)
            .await
            .map_err(StoreError::Unavailable)?;
        let address = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok((out.status.success() && !address.is_empty()).then_some(address))
    }
}

fn refusal(owner: &dyn Owner) -> Option<Prepared> {
    match owner.accepts("Trust and build this?") {
        Some(true) => None,
        Some(false) => Some(Prepared::Declined),
        None => Some(Prepared::NobodyToAsk),
    }
}

struct Question<'a> {
    checkout: &'a Path,
    candidate: &'a Candidate,
    first: bool,
    known: Option<&'a str>,
    new_address: Option<&'a str>,
    old_address: Option<&'a str>,
}

impl Question<'_> {
    fn text(&self) -> String {
        let candidate = self.candidate;
        let mut lines = Vec::new();
        if self.first {
            lines.push(format!(
                "Lucidos builds from a protected copy of {}, which agents cannot change.",
                printable(&self.checkout.to_string_lossy())
            ));
            lines.push(format!("It starts at commit {}.", short(&candidate.head)));
        }
        match (self.new_address, self.old_address) {
            (Some(new), Some(old)) => lines.push(format!(
                "Origin changed from {} to {}. Lucidos will trust main from the new address.",
                printable(old),
                printable(new)
            )),
            (Some(new), None) => lines.push(format!(
                "Origin is {}. Lucidos will trust main from there.",
                printable(new)
            )),
            (None, _) => {}
        }
        if candidate.goes_back {
            lines.push(format!(
                "This checkout lacks commits that the last trusted main, {}, has.",
                short(self.known.unwrap_or_default())
            ));
        }
        let commits: Vec<String> = candidate.commits.iter().map(describe).collect();
        let beyond = if self.first {
            "Commits that origin did not have at the last fetch"
        } else {
            "Commits to review"
        };
        section(&mut lines, beyond, &commits);
        section(&mut lines, "Uncommitted changes", &candidate.changed);
        section(&mut lines, "Untracked files", &candidate.untracked);
        lines.join("\n")
    }
}

fn describe(commit: &ReviewCommit) -> String {
    format!(
        "{} {} ({})",
        short(&commit.id),
        commit.subject,
        commit.author
    )
}

fn section(lines: &mut Vec<String>, title: &str, entries: &[String]) {
    if entries.is_empty() {
        return;
    }
    lines.push(format!("{title} ({}):", entries.len()));
    lines.extend(entries.iter().take(LISTED).map(|e| format!("  {e}")));
    if entries.len() > LISTED {
        lines.push(format!("  and {} more", entries.len() - LISTED));
    }
}

fn short(commit: &str) -> &str {
    commit.get(..10).unwrap_or(commit)
}
