//! Helpers that the inline and the integration tests of `command_guard` share.

use super::*;
use serde_json::json;

pub const TEXT_ONLY: CommandSite<'static> = CommandSite::TextOnly { root: None };

pub fn bash(cmd: &str) -> StaticVerdict {
    static_classify(tn::RUN_BASH, &json!({ "command": cmd }), TEXT_ONLY)
}

pub fn assert_settled(v: StaticVerdict, lane: RiskLane, ctx: &str) {
    assert_eq!(v, StaticVerdict::Settled(lane), "{ctx}");
}

pub fn assert_needs_judge(v: StaticVerdict, ctx: &str) {
    assert!(
        matches!(v, StaticVerdict::NeedsJudge(_)),
        "{ctx} — expected NeedsJudge, got {v:?}"
    );
}

// --- Static fallback (judge off / unavailable) --------------------------

pub fn fb_bash(cmd: &str) -> JudgedClassification {
    fallback_classify(
        &JudgeInput {
            tool_name: tn::RUN_BASH.to_string(),
            command: cmd.to_string(),
            out_of_workspace: false,
            fast_path_refused: false,
            script_sources: vec![],
        },
        TEXT_ONLY,
    )
}

/// A fresh directory in the temp folder of this process, which the guard
/// counts as scratch. No agent session may write `/tmp`.
pub fn scratch_dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// A workspace holding `data/sub/a.txt`, beside an `outside` directory
/// holding `keep.txt`. The temp dir is held so it outlives the test.
pub struct Disk {
    pub _dir: tempfile::TempDir,
    pub ws: PathBuf,
    pub outside: PathBuf,
}

pub fn disk() -> Disk {
    let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let ws = dir.path().join("ws");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(ws.join("data/sub")).unwrap();
    std::fs::write(ws.join("data/sub/a.txt"), "a").unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep.txt"), "keep").unwrap();
    Disk {
        _dir: dir,
        ws,
        outside,
    }
}

impl Disk {
    /// Lay down `data/<name>` as a symlink to `target`.
    pub fn link(&self, name: &str, target: &Path) {
        std::os::unix::fs::symlink(target, self.ws.join("data").join(name)).unwrap();
    }

    pub fn static_lane(&self, cmd: &str) -> StaticVerdict {
        static_classify(
            tn::RUN_BASH,
            &json!({ "command": cmd }),
            CommandSite::Workspace(&self.ws),
        )
    }

    pub fn fallback(&self, tool_name: &str, cmd: &str) -> JudgedClassification {
        fallback_classify(
            &JudgeInput {
                tool_name: tool_name.to_string(),
                command: cmd.to_string(),
                out_of_workspace: false,
                fast_path_refused: false,
                script_sources: vec![],
            },
            CommandSite::Workspace(&self.ws),
        )
    }

    pub fn assert_escapes(&self, cmd: &str) {
        let c = self.fallback(tn::RUN_BASH, cmd);
        assert_eq!(c.lane, RiskLane::IrreversibleDanger, "{cmd}");
        assert_eq!(
            c.category,
            Some(SideEffectCategory::OutOfWorkspaceDestruction),
            "{cmd}"
        );
        let StaticVerdict::NeedsJudge(ji) = self.static_lane(cmd) else {
            panic!("{cmd} must reach the judge");
        };
        assert!(ji.out_of_workspace, "{cmd} must carry the marker");
    }

    /// The guard cannot place the target. The command asks, and nothing
    /// claims a path outside.
    pub fn assert_asks_in_doubt(&self, cmd: &str) {
        let c = self.fallback(tn::RUN_BASH, cmd);
        assert_eq!(c.lane, RiskLane::IrreversibleDanger, "{cmd}");
        assert_eq!(c.category, Some(SideEffectCategory::Other), "{cmd}");
    }

    pub fn assert_checkpointed(&self, cmd: &str) {
        assert_eq!(
            self.fallback(tn::RUN_BASH, cmd).lane,
            RiskLane::ReversibleDanger,
            "{cmd}"
        );
    }
}

// --- A leading cd into the workspace root -------------------------------
