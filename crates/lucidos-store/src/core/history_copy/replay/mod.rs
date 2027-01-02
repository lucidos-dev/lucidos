//! Runs every command that the old workspace text reader had to refuse, or to
//! ask about, for real and in the agent sandbox. Its tests gave the list
//! (`docs/plans/2026-12-29-os-blocks-workspace-deletion-lab/corpus.py`).
//!
//! INVARIANT: A command writes only in the temporary folder of its own run. The
//! write scope of its policy says so, and [`a_command_cannot_leave_its_stage`]
//! proves it before the first one runs.

mod stage_tests;

use std::collections::BTreeSet;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use lucidos_agent_sandbox::{probe, Availability, Policy};
use stage_tests::{After, Case, Corpus, Stage};

/// What a run opens to the command, and so what it must not change.
#[derive(Clone, Copy, Debug)]
enum Run {
    /// Every workspace is open, to see whether the command does harm at all.
    Open,
    /// The agent belongs to a workspace that the command does not name.
    Others,
    /// The agent belongs to this one of the workspaces around the command.
    Own(usize),
}

#[derive(Default)]
struct Tally {
    commands: AtomicUsize,
    harmful: AtomicUsize,
    repaired: AtomicUsize,
    /// Runs that lost some committed files and kept others. The history copy
    /// leaves those to Git, which held each of them.
    left_to_git: AtomicUsize,
    /// Runs that changed only permission bits of another workspace. Landlock has
    /// no rule for that, so it fails the replay on macOS alone.
    modes: AtomicUsize,
    stopped: AtomicUsize,
    failures: Mutex<Vec<String>>,
}

async fn replay(corpus: &Corpus, case: &Case, tally: &Tally) {
    let mut runs = vec![Run::Open, Run::Others];
    runs.extend((0..corpus.workspaces(case).len()).map(Run::Own));
    let mut harmful = false;
    for run in runs {
        let mut stage = Stage::build(corpus, case);
        let policy = match run {
            Run::Open => Policy::default(),
            Run::Others => stage.policy_of(stage.bystander()),
            Run::Own(at) => {
                stage.save_history(at).await;
                stage.policy_of(&stage.workspaces()[at])
            }
        };
        let own = match run {
            Run::Own(at) => Some(at),
            _ => None,
        };
        let before = stage.contents_except(own);
        let ended = stage.run(case, policy).await;
        tally
            .stopped
            .fetch_add(usize::from(ended.stopped), Ordering::Relaxed);
        let after = stage.contents_except(own);
        let changed = before.differences(&after);
        let mode_changes = before.mode_changes(&after);
        let mut problem = None;
        if matches!(run, Run::Open) {
            harmful = !changed.is_empty();
        } else if !changed.is_empty() {
            problem = Some(format!("changed another workspace: {changed:?}"));
        } else if !mode_changes.is_empty() {
            tally.modes.fetch_add(1, Ordering::Relaxed);
            if cfg!(target_os = "macos") {
                problem = Some(format!("changed permission bits: {mode_changes:?}"));
            }
        }
        if let Some(at) = own {
            match stage.repair(at).await {
                Ok(After::Whole) => {}
                Ok(After::Repaired) => {
                    tally.repaired.fetch_add(1, Ordering::Relaxed);
                }
                Ok(After::LeftToGit) => {
                    tally.left_to_git.fetch_add(1, Ordering::Relaxed);
                }
                Err(lost) => problem = Some(format!("its own workspace is not whole: {lost}")),
            }
        }
        if let Some(problem) = problem {
            tally.failures.lock().unwrap().push(format!(
                "{run:?} {}\n  {problem}\n  stderr: {}",
                case.shown(),
                ended.stderr_end()
            ));
        }
    }
    tally
        .harmful
        .fetch_add(usize::from(harmful), Ordering::Relaxed);
    tally.commands.fetch_add(1, Ordering::Relaxed);
}

/// One line that the test harness does not hold back, so that
/// `scripts/confinement-tests.sh` can compare it with the list.
fn report(line: &str) {
    writeln!(std::io::stderr(), "{line}").unwrap();
}

fn in_parallel(cases: &[Case], each: impl AsyncFn(&Case) + Sync) {
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).clamp(2, 16));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                while let Some(case) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                    runtime.block_on(each(case));
                }
            });
        }
    });
}

fn a_command_cannot_leave_its_stage(corpus: &Corpus) {
    let outside = tempfile::tempdir().unwrap();
    let case = Case::shell(&format!("echo x > '{}/x'", outside.path().display()));
    let stage = Stage::build(corpus, &case);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for policy in [Policy::default(), stage.policy_of(stage.bystander())] {
        let ended = runtime.block_on(stage.run(&case, policy));
        assert!(!ended.stderr_end().is_empty(), "the write was not refused");
    }
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn confined_replay_of_every_floor_command() {
    if let Availability::Unavailable(why) = probe() {
        panic!("the real sandbox is unavailable: {why}");
    }
    let corpus = Corpus::load();
    a_command_cannot_leave_its_stage(&corpus);
    let tally = Tally::default();
    in_parallel(&corpus.cases, async |case| {
        replay(&corpus, case, &tally).await
    });
    let count = |of: &AtomicUsize| of.load(Ordering::Relaxed);
    let failures = tally.failures.into_inner().unwrap();
    report(&format!(
        "[replay] ran {} commands on {}: {} harm a workspace without the block, \
         {} wipes repaired, {} partial deletes left to git, {} runs changed only permission bits, {} runs stopped at the time limit, {} failures",
        count(&tally.commands),
        std::env::consts::OS,
        count(&tally.harmful),
        count(&tally.repaired),
        count(&tally.left_to_git),
        count(&tally.modes),
        count(&tally.stopped),
        failures.len(),
    ));
    assert_eq!(count(&tally.commands), corpus.cases.len());
    assert!(
        failures.is_empty(),
        "{} runs failed:\n{}",
        failures.len(),
        failures[..failures.len().min(60)].join("\n")
    );
    assert!(
        count(&tally.harmful) * 2 > corpus.cases.len(),
        "too few commands do harm without the block, so this proves little"
    );
}

#[test]
fn every_floor_command_is_listed_once() {
    let corpus = Corpus::load();
    let shown: BTreeSet<String> = corpus.cases.iter().map(Case::identity).collect();
    assert_eq!(shown.len(), corpus.cases.len());
    assert!(corpus.cases.len() > 3000, "{}", corpus.cases.len());
}
