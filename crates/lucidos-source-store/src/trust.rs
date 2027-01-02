//! Deciding whether the commit `main` holds may be built.

use std::path::Path;

use crate::git::{text, Call, CANDIDATE_REF, WHOLE_HISTORY};
use crate::record::{ApprovedWork, LandingKind, MainMove, TrustRecord, Verdict};
use crate::{is_object_id, AccessFinding, CheckoutGit, SourceStore, StoreError};

/// What the caller read from the checkout just now.
pub struct Checkout<'a> {
    pub git: &'a dyn CheckoutGit,
    pub main: &'a str,
    /// The address `origin` has there. An agent can edit it.
    pub origin: Option<&'a str>,
    /// A `lucidos` CLI that agents cannot write, for the merge drivers.
    pub cli: Option<&'a Path>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    Trusted,
    AwaitsOwner(Why),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// Lucidos landed `commit`, and its content is not the approved work alone.
    LandingDiffers { commit: String, files: Vec<String> },
    /// Neither a landing nor origin explains `commit`. Origin can hold it all the
    /// same, when a push by this host brought it there.
    MadeByHand { commit: String },
    /// Origin might explain `commit`, and the store could not ask it.
    OriginUnchecked {
        commit: String,
        reason: String,
        /// Set when the origin itself said why.
        access: Option<AccessFinding>,
    },
}

impl Why {
    pub fn commit(&self) -> &str {
        match self {
            Self::LandingDiffers { commit, .. }
            | Self::MadeByHand { commit }
            | Self::OriginUnchecked { commit, .. } => commit,
        }
    }
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let commit = self.commit();
        let short = commit.get(..10).unwrap_or(commit);
        match self {
            Self::LandingDiffers { files, .. } => write!(
                f,
                "{short} landed with content beyond the change you approved, in: {}",
                files.join(", ")
            ),
            Self::MadeByHand { .. } => write!(
                f,
                "Lucidos did not land {short}, and origin's main did not get it from elsewhere."
            ),
            Self::OriginUnchecked { reason, .. } => {
                write!(f, "Lucidos could not check {short} with origin: {reason}")
            }
        }
    }
}

impl SourceStore {
    /// Bring trusted `main` up to the checkout's `main`, when the store can
    /// prove each step between them. The same call after a restart picks up
    /// where a crash cut it off.
    pub async fn settle(&self, checkout: &Checkout<'_>) -> Result<Standing, StoreError> {
        let answer = self.judge_main(checkout).await;
        self.record_answer(checkout.main, &answer).await?;
        answer
    }

    async fn judge_main(&self, checkout: &Checkout<'_>) -> Result<Standing, StoreError> {
        let record = self.record()?;
        if record.trusted_main == checkout.main {
            return Ok(Standing::Trusted);
        }
        self.import(checkout.git, &[checkout.main]).await?;
        let record = self.judge_moves(record, checkout).await?;
        if let Some(why) = self.unproven(&record, checkout).await? {
            return Ok(Standing::AwaitsOwner(why));
        }
        self.trust(&record.trusted_main, checkout.main).await
    }

    /// The owner accepts `commit` as `main`, whatever explains it.
    pub async fn confirm(
        &self,
        checkout: &dyn CheckoutGit,
        commit: &str,
    ) -> Result<(), StoreError> {
        self.import(checkout, &[commit]).await?;
        let from = self.record()?.trusted_main;
        match self.trust(&from, commit).await? {
            Standing::Trusted => Ok(()),
            Standing::AwaitsOwner(_) => Err(StoreError::Unavailable(
                "trusted main moved meanwhile, so confirm again".into(),
            )),
        }
    }

    /// The owner accepts `commit` from a review of the checkout's `main`. A
    /// review can be older than `main`, and trust never goes back to it.
    pub async fn confirm_reviewed(
        &self,
        checkout: &dyn CheckoutGit,
        main: &str,
        commit: &str,
    ) -> Result<(), StoreError> {
        if !is_object_id(commit) {
            return Err(StoreError::Unavailable("that is no commit id".into()));
        }
        self.import(checkout, &[main]).await?;
        let on_main = self.holds(commit).await? && self.is_ancestor(commit, main).await?;
        if !on_main {
            return Err(StoreError::Unavailable(
                "main no longer has that commit".into(),
            ));
        }
        if commit != main
            && self
                .is_ancestor(commit, &self.record()?.trusted_main)
                .await?
        {
            return Ok(());
        }
        self.confirm(checkout, commit).await
    }

    async fn judge_moves(
        &self,
        record: TrustRecord,
        checkout: &Checkout<'_>,
    ) -> Result<TrustRecord, StoreError> {
        let mut judged = Vec::new();
        for planned in record.moves.iter().filter(|m| m.verdict.is_none()) {
            match self
                .judge_move(planned, &record.trusted_main, checkout)
                .await
            {
                Ok(verdict) => judged.push((planned.clone(), verdict)),
                Err(StoreError::Mismatch(_))
                    if !self.reached(&planned.to, checkout.main).await? => {}
                Err(e) => return Err(e),
            }
        }
        let mut updated = self
            .edit_record(|record| {
                for (planned, verdict) in &judged {
                    // INVARIANT: Keep ancestry-only lane verdicts out of trusted.json so an older
                    // engine that drops `kind` on rewrite cannot leave a Direct move pre-approved.
                    if planned.kind == LandingKind::LaneIntegration
                        && *verdict == Verdict::Reproduced
                    {
                        continue;
                    }
                    for known in record.moves.iter_mut().filter(|m| m.is_same(planned)) {
                        known.verdict = Some(verdict.clone());
                    }
                }
                record.clone()
            })
            .await?;
        for (planned, verdict) in judged {
            for known in updated.moves.iter_mut().filter(|m| m.is_same(&planned)) {
                known.verdict = Some(verdict.clone());
            }
        }
        Ok(updated)
    }

    /// Git can delete the commits of a move or push that never happened, so only
    /// one that `main` holds must be readable.
    async fn reached(&self, commit: &str, main: &str) -> Result<bool, StoreError> {
        Ok(self.holds(commit).await? && self.is_ancestor(commit, main).await?)
    }

    async fn judge_move(
        &self,
        planned: &MainMove,
        trusted_main: &str,
        checkout: &Checkout<'_>,
    ) -> Result<Verdict, StoreError> {
        let mut commits = vec![planned.from.as_str(), planned.to.as_str()];
        for work in &planned.work {
            match work {
                ApprovedWork::Snapshot(snapshot) | ApprovedWork::Unproven { snapshot } => {
                    commits.push(snapshot)
                }
                ApprovedWork::Undo { landed, before } => {
                    commits.push(landed);
                    commits.extend(before.as_deref());
                }
            }
        }
        self.import(checkout.git, &commits).await?;
        self.judge(planned, trusted_main, checkout.cli).await
    }

    /// The first step back from `main` that nothing explains, or `None` when
    /// the steps reach trusted `main`.
    async fn unproven(
        &self,
        record: &TrustRecord,
        checkout: &Checkout<'_>,
    ) -> Result<Option<Why>, StoreError> {
        let mut commit = checkout.main;
        let mut left: Vec<&MainMove> = record.moves.iter().collect();
        while commit != record.trusted_main {
            if let Some(from) = step_back(&mut left, commit) {
                commit = from;
                continue;
            }
            if let Some(MainMove {
                verdict: Some(Verdict::Differs { files }),
                ..
            }) = left.iter().find(|m| m.to == commit)
            {
                return Ok(Some(Why::LandingDiffers {
                    commit: commit.to_string(),
                    files: files.clone(),
                }));
            }
            return self.missing_from_origin(record, checkout, commit).await;
        }
        Ok(None)
    }

    /// `None` when `commit` was `main` at the confirmed origin, on the way from
    /// trusted `main`.
    async fn missing_from_origin(
        &self,
        record: &TrustRecord,
        checkout: &Checkout<'_>,
        commit: &str,
    ) -> Result<Option<Why>, StoreError> {
        let Some(address) = checkout.origin else {
            return Ok(Some(Why::MadeByHand {
                commit: commit.to_string(),
            }));
        };
        let stopped = |reason: String, access| {
            Ok(Some(Why::OriginUnchecked {
                commit: commit.to_string(),
                reason,
                access,
            }))
        };
        let unchecked = |reason| stopped(reason, None);
        let Some(origin) = &record.origin else {
            return unchecked(format!("nobody confirmed the origin address {address}"));
        };
        if origin.url != address {
            return unchecked(format!(
                "the origin address changed from {} to {address}",
                origin.url
            ));
        }
        let tip = match self.fetch_origin_main(origin).await {
            Ok(tip) => tip,
            Err(e @ StoreError::NoAccess(finding)) => return stopped(e.to_string(), Some(finding)),
            Err(e) => return unchecked(e.to_string()),
        };
        let trusted = record.trusted_main.as_str();
        let passed = self.was_main_of(&tip, commit, trusted).await?
            || self
                .was_origin_before_own_push(&origin.url, &tip, commit, trusted)
                .await?;
        if !passed || !self.is_ancestor(trusted, commit).await? {
            return Ok(Some(Why::MadeByHand {
                commit: commit.to_string(),
            }));
        }
        // INVARIANT: This host pushes its own landings to origin. A landing that
        // waits for the owner does not become trusted by coming back from there.
        for planned in &record.moves {
            let Some(Verdict::Differs { files }) = &planned.verdict else {
                continue;
            };
            if self.reached(&planned.to, commit).await?
                && !self.is_ancestor(&planned.to, trusted).await?
            {
                return Ok(Some(Why::LandingDiffers {
                    commit: planned.to.clone(),
                    files: files.clone(),
                }));
            }
        }
        self.brought_by_own_push(record, &tip, commit).await
    }

    /// Whether `commit` was `main` on the way from `trusted` to `tip`.
    async fn was_main_of(
        &self,
        tip: &str,
        commit: &str,
        trusted: &str,
    ) -> Result<bool, StoreError> {
        if tip == commit {
            return Ok(true);
        }
        let range = format!("^{trusted}");
        let line = self
            .git_text(&["rev-list", "--first-parent", tip, &range])
            .await?;
        Ok(line.lines().any(|passed| passed == commit))
    }

    /// Whether `commit` was `main` at the currently confirmed origin just before
    /// one of this host's own pushes built on it and replaced it. This covers a
    /// lane catch-up merge whose second parent is that origin tip.
    async fn was_origin_before_own_push(
        &self,
        origin_url: &str,
        tip: &str,
        commit: &str,
        trusted: &str,
    ) -> Result<bool, StoreError> {
        for push in self.record()?.pushes {
            if push.origin.as_deref() != Some(origin_url) {
                continue;
            }
            if !self.reached(&push.to, tip).await? || self.is_ancestor(&push.to, trusted).await? {
                continue;
            }
            if let Some(before) = &push.before {
                if self.holds(before).await?
                    && self.is_ancestor(before, &push.to).await?
                    && self.was_main_of(before, commit, trusted).await?
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// INVARIANT: A push by this host carries every commit under it to origin.
    /// One that neither a landing nor origin's earlier `main` explains does not
    /// become trusted by coming back from there.
    async fn brought_by_own_push(
        &self,
        record: &TrustRecord,
        tip: &str,
        commit: &str,
    ) -> Result<Option<Why>, StoreError> {
        let trusted = record.trusted_main.as_str();
        // A push can start after the settle read its record, and before the fetch.
        for push in self.record()?.pushes {
            if !self.reached(&push.to, tip).await? || self.is_ancestor(&push.to, trusted).await? {
                continue;
            }
            let mut at = if self.is_ancestor(&push.to, commit).await? {
                push.to.as_str()
            } else if self.is_ancestor(commit, &push.to).await? {
                commit
            } else {
                continue;
            };
            let mut left: Vec<&MainMove> = record.moves.iter().collect();
            while let Some(from) = step_back(&mut left, at) {
                at = from;
            }
            if self.is_ancestor(at, trusted).await? {
                continue;
            }
            let explained = match &push.before {
                Some(before) if self.holds(before).await? => {
                    self.was_main_of(before, at, trusted).await?
                }
                _ => false,
            };
            if !explained {
                return Ok(Some(Why::MadeByHand {
                    commit: at.to_string(),
                }));
            }
        }
        Ok(None)
    }

    /// Move trusted `main`, unless another workspace moved it since `from` was read.
    async fn trust(&self, from: &str, commit: &str) -> Result<Standing, StoreError> {
        self.point_trusted_ref_at(commit).await?;
        let mut passed = Vec::new();
        let record = self.record()?;
        for planned in record.moves {
            if self.reached(&planned.to, commit).await? {
                passed.push(planned);
            }
        }
        let mut pushed = Vec::new();
        for push in record.pushes {
            if self.reached(&push.to, commit).await? {
                pushed.push(push);
            }
        }
        let now = self
            .edit_record(|record| {
                if record.trusted_main == from {
                    record.trusted_main = commit.to_string();
                    record.candidate = None;
                    record.review = None;
                    record
                        .moves
                        .retain(|m| !passed.iter().any(|done| done.is_same(m)));
                    record.pushes.retain(|push| !pushed.contains(push));
                }
                record.trusted_main.clone()
            })
            .await?;
        if now != commit {
            self.point_trusted_ref_at(&now).await?;
            return Err(StoreError::Unavailable(
                "another workspace moved trusted main meanwhile".into(),
            ));
        }
        self.git_text(&["update-ref", "-d", CANDIDATE_REF]).await?;
        for push in &pushed {
            self.forget_push(push).await?;
        }
        Ok(Standing::Trusted)
    }

    /// Pack the store's repository when enough landings piled up.
    pub async fn tidy(&self) -> Result<(), StoreError> {
        let call = Call {
            timeout: Some(WHOLE_HISTORY),
            ..Call::default()
        };
        let out = self.git_call(&["gc", "--auto", "--quiet"], call).await?;
        text("gc", out).map(drop)
    }
}

/// The commit that a reproduced landing moved `main` from, to reach `commit`.
fn step_back<'a>(left: &mut Vec<&'a MainMove>, commit: &str) -> Option<&'a str> {
    let index = left
        .iter()
        .position(|m| m.to == commit && m.verdict == Some(Verdict::Reproduced))?;
    Some(&left.swap_remove(index).from)
}
