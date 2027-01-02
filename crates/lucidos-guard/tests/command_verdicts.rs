//! How a command is classified on disk and by the fallback. Each command is
//! parser input: no test runs one.

use lucidos_guard::core::environment_variables::is_code_injecting_env_name;
use lucidos_guard::core::shell::BashDirectoryResolution;
use lucidos_guard::engine::command_guard::*;
use lucidos_guard::llm::tool_names as tn;
use serde_json::json;
use std::path::{Path, PathBuf};
#[path = "support/verdicts.rs"]
mod verdicts;
use verdicts::*;

impl Disk {
    fn assert_unmarked(&self, cmd: &str) {
        let StaticVerdict::NeedsJudge(ji) = self.static_lane(cmd) else {
            panic!("{cmd} must reach the judge");
        };
        assert!(!ji.out_of_workspace, "{cmd} must not carry the marker");
    }
}

#[test]
fn phase7_disk_operations_in_shell_data_are_not_catastrophic() {
    for command in [
        "cat > data/example.txt <<'EOF'\nmkfs.ext4 /dev/sda\nEOF",
        "cat <<'EOF'\n$(dd if=/dev/zero of=/dev/rdisk0)\nEOF",
        "cat <<'EOF'\n`mkfs.ext4 /dev/sda`\nEOF",
        "cat <<EOF\nmkfs.ext4 /dev/sda\nEOF",
        "cat - {a,b} <<'EOF'\nmkfs.ext4 /dev/sda\nEOF",
        "printf '%s\\n' 'mkfs.ext4 /dev/sda'",
        "printf '%s\\n' '> /dev/sda'",
        "printf '%s\\n' 2>&1 '> /dev/sda'",
        "printf '%s\\n' 0<&1 '>| /dev/sda'",
        "printf '%s\\n' '>& /dev/sda'",
        "printf '%s\\n' '<> /dev/sda'",
        "printf '%s\\n' '>>! /dev/disk0'",
        "printf '%s\\n' '>>| /dev/sda'",
        "printf '%s\\n' '&>> /dev/sda'",
        "printf '%s\\n' '{ mkfs.ext4 /dev/sda; }'",
        "printf '%s\\n' '(mkfs.ext4 /dev/sda)'",
        "printf '%s\\n' 'if true; then mkfs.ext4 /dev/sda; fi'",
        "printf '%s\\n' 'echo /dev/sda | xargs mkfs.ext4'",
        "cat <<'EOF'\necho of=/dev/sda | xargs dd if=/dev/zero\nEOF",
        "printf '%s\\n' 'mkfs.ext4 /dev/sda' &>/dev/null",
        "cat <<'EOF' &>/dev/null\nmkfs.ext4 /dev/sda\nEOF",
        "cat &>/dev/null cat <<'EOF'\nmkfs.ext4 /dev/sda\nEOF",
        "cat <<'EOF' >| /tmp/example\nmkfs.ext4 /dev/sda\nEOF",
        "cat <<'EOF' >>| /tmp/example\nmkfs.ext4 /dev/sda\nEOF",
        "cat '|' <<'EOF'\nmkfs.ext4 /dev/sda\nEOF",
        "cat <<'EOF'; printf x | cat\nmkfs.ext4 /dev/sda\nEOF",
        "cat <<'EOF' || printf x | cat\nmkfs.ext4 /dev/sda\nEOF",
        "echo 'dd if=/dev/zero of=/dev/sda'",
        "# mkfs.ext4 /dev/sda\ngit status",
        "  # mkfs.ext4 /dev/sda\n\n # dd of=/dev/sda\ngit status",
        "# mkfs.ext4 /dev/sda",
        "cat > /dev/null <<'EOF'\n> /dev/sda\nEOF",
    ] {
        assert_eq!(catastrophic_reason_for_command(command), None, "{command}");
        for tool in [tn::RUN_BASH, tn::RUN_BASH_BACKGROUND] {
            assert_ne!(
                static_classify(tool, &json!({"command": command}), TEXT_ONLY),
                StaticVerdict::Settled(RiskLane::Catastrophic),
                "{tool}: {command}",
            );
        }
    }
}

#[test]
fn phase7_background_redirect_preserves_both_shell_interpretations() {
    for command in [
        "true &>/dev/null mkfs.ext4 /dev/sda",
        "sh -c 'true &>/dev/null mkfs.ext4 /dev/sda'",
        "true &>>/dev/null mkfs.ext4 /dev/sda",
        "dd &>/dev/null of=/dev/sda",
        "cat &>/dev/null sh <<'EOF'\nmkfs.ext4 /dev/sda\nEOF",
    ] {
        assert!(
            catastrophic_reason_for_command(command).is_some(),
            "{command}"
        );
        for tool in [tn::RUN_BASH, tn::RUN_BASH_BACKGROUND] {
            assert_eq!(
                static_classify(tool, &json!({"command": command}), TEXT_ONLY),
                StaticVerdict::Settled(RiskLane::Catastrophic),
                "{tool}: {command}",
            );
        }
    }
}

#[test]
fn phase7_unproven_compounds_keep_the_original_floor() {
    for body in ["mkfs.ext4 /dev/sda"] {
        for wrapper in ["unshare", "fakeroot", "nsenter", "pkexec", "proot"] {
            for command in [
                format!("{{ cat <<'EOF'; }} | {wrapper}\n{body}\nEOF"),
                format!("( cat <<'EOF' ) | {wrapper}\n{body}\nEOF"),
                format!("if true; then cat <<'EOF'; fi | {wrapper}\n{body}\nEOF"),
                format!("for item in once; do cat <<'EOF'; done | {wrapper}\n{body}\nEOF"),
                format!("{{ cat <<'EOF'\n{body}\nEOF\n}} | {wrapper}"),
                format!("( cat <<'EOF'\n{body}\nEOF\n) | {wrapper}"),
                format!("if true; then cat <<'EOF'\n{body}\nEOF\nfi | {wrapper}"),
                format!("for item in once; do cat <<'EOF'\n{body}\nEOF\ndone | {wrapper}"),
            ] {
                assert!(
                    catastrophic_reason_for_command(&command).is_some(),
                    "{command}"
                );
                for tool in [tn::RUN_BASH, tn::RUN_BASH_BACKGROUND] {
                    assert_eq!(
                        static_classify(tool, &json!({"command": command}), TEXT_ONLY),
                        StaticVerdict::Settled(RiskLane::Catastrophic),
                        "{tool}: {command}",
                    );
                }
            }
        }
    }
}

#[test]
fn phase7_background_redirect_siblings_do_not_consume_recursion() {
    for count in [8, 64] {
        for text in ["mkfs.ext4 /dev/sda"] {
            let command = format!(
                "printf '%s' '{text}' &>/dev/null {}",
                "true &>/dev/null ".repeat(count),
            );
            assert_eq!(catastrophic_reason_for_command(&command), None, "{command}");
            for tool in [tn::RUN_BASH, tn::RUN_BASH_BACKGROUND] {
                assert_ne!(
                    static_classify(tool, &json!({"command": command}), TEXT_ONLY),
                    StaticVerdict::Settled(RiskLane::Catastrophic),
                    "{tool}: {command}",
                );
            }
        }
    }
}

#[test]
fn phase7_stdin_wrappers_keep_the_disk_floor() {
    for wrapper in ["xargs", "gxargs", "parallel"] {
        for command in [
            format!("echo /dev/sda | {wrapper} mkfs.ext4"),
            format!("echo of=/dev/sda | {wrapper} dd if=/dev/zero"),
        ] {
            assert!(
                catastrophic_reason_for_command(&command).is_some(),
                "{command}"
            );
            for tool in [tn::RUN_BASH, tn::RUN_BASH_BACKGROUND] {
                assert_eq!(
                    static_classify(tool, &json!({"command": command}), TEXT_ONLY),
                    StaticVerdict::Settled(RiskLane::Catastrophic),
                    "{tool}: {command}",
                );
            }
        }
    }
}

#[test]
fn phase7_disk_operations_that_execute_remain_catastrophic() {
    for command in [
        "# harmless comment\nmkfs.ext4 /dev/sda",
        "# harmless comment\necho of=/dev/sda | xargs dd if=/dev/zero",
        "mkfs.ext4 /dev/sda",
        "{ dd o'f='/dev/sda; }",
        "( dd o'f='/dev/sda )",
        "sudo mkfs.apfs /dev/disk0",
        "dd if=/dev/zero of=/dev/rdisk0",
        "printf x > /dev/mapper/example",
        "printf x >| /dev/sda",
        "printf x >! /dev/disk0",
        "printf x >>! /dev/disk0",
        "printf x >>| /dev/sda",
        "printf x &>> /dev/sda",
        "printf x >&/dev/sda",
        "printf x >& /dev/sda",
        "printf x &>/dev/sda",
        "printf x <> /dev/sda",
        "cat <<'EOF' > /dev/sda\ntext\nEOF",
        "cat <<'EOF' | sh\nmkfs.ext4 /dev/sda\nEOF",
        "sh <<'EOF'\nmkfs.ext4 /dev/sda\nEOF",
        "cat <<EOF\n$(dd if=/dev/zero of=/dev/sda)\nEOF",
        "cat <<EOF\n`mkfs.ext4 /dev/sda`\nEOF",
        "printf '%s' \"$(dd if=/dev/zero of=/dev/sda)\"",
        "git status; env bash -c 'mkfs.ext4 /dev/sda'",
        "eval 'mkfs.ext4 /dev/sda'",
        "sh <<'EOF'\nmkfs.ext4 /dev/sda",
        "cat <<'EOF'\nsafe\nEOF\nmkfs.ext4 /dev/sda",
    ] {
        assert!(
            catastrophic_reason_for_command(command).is_some(),
            "{command}"
        );
        for tool in [tn::RUN_BASH, tn::RUN_BASH_BACKGROUND] {
            assert_eq!(
                static_classify(tool, &json!({"command": command}), TEXT_ONLY),
                StaticVerdict::Settled(RiskLane::Catastrophic),
                "{tool}: {command}",
            );
        }
    }
    for tool in [tn::RUN_PYTHON, tn::RUN_PYTHON_BACKGROUND] {
        let code = "import subprocess; subprocess.run(['dd', 'if=/dev/zero', 'of=/dev/sda'])";
        assert_eq!(
            static_classify(tool, &json!({"code": code}), TEXT_ONLY),
            StaticVerdict::Settled(RiskLane::Catastrophic),
            "{tool}: {code}",
        );
    }
}

#[test]
fn phase7_disk_character_devices_are_not_raw_disks() {
    for command in [
        "dd if=/dev/zero of=/dev/null",
        "printf x > /dev/stdout",
        "printf x > /dev/zero",
        "printf x >| /dev/null",
        "printf x >! /dev/stdout",
        "printf x >>! /dev/stdout",
        "printf x >>| /dev/null",
        "printf x &>> /dev/null",
        "printf x >& /dev/null",
        "printf x >&/dev/stdout",
        "printf x &>/dev/null",
        "printf x <> /dev/null",
    ] {
        assert_eq!(catastrophic_reason_for_command(command), None, "{command}");
    }
}

#[test]
fn data_that_names_an_operation_is_not_catastrophic_for_any_tool() {
    for command in [
        "cat > fixture.rs <<'EOF'\nmkfs.ext4 /dev/sda\nEOF",
        "python3 - <<'PY'\nfrom pathlib import Path\nPath('handoff.md').write_text('Use mkfs.ext4 /dev/sda')\nPY",
        "cat <<'EOF'\n$(mkfs.ext4 /dev/sda)\nEOF",
        "printf '%s\\n' 2>&1 'mkfs.ext4 /dev/sda'",
        "cat <<'EOF' &>/dev/null\nmkfs.ext4 /dev/sda\nEOF",
        "cat &>/dev/null cat <<'EOF'\nmkfs.ext4 /dev/sda\nEOF",
        "cat <<'EOF' >| /tmp/example\nmkfs.ext4 /dev/sda\nEOF",
        "cat '|' <<'EOF'\nmkfs.ext4 /dev/sda\nEOF",
        "cat <<'EOF'; printf x | cat\nmkfs.ext4 /dev/sda\nEOF",
        "cat <<'EOF' || printf x | cat\nmkfs.ext4 /dev/sda\nEOF",
    ] {
        assert_eq!(catastrophic_reason_for_command(command), None, "{command}");
        for tool in [tn::RUN_BASH, tn::RUN_BASH_BACKGROUND] {
            assert_ne!(static_classify(tool, &json!({"command": command, "code": command}), TEXT_ONLY),
                StaticVerdict::Settled(RiskLane::Catastrophic), "{tool}: {command}");
        }
    }
    for tool in [tn::RUN_PYTHON, tn::RUN_PYTHON_BACKGROUND] {
        for (catastrophic, code) in [
            (
                false,
                "from pathlib import Path\nPath('handoff.md').write_text('Use mkfs.ext4 /dev/sda')",
            ),
            (
                false,
                "description = 'mkfs.ext4 /dev/sda'\nprint(description)",
            ),
            (
                true,
                "'''script'''\nimport subprocess\nsubprocess.run(['mkfs.ext4', '/dev/sda'])",
            ),
        ] {
            assert_eq!(
                static_classify(tool, &json!({"code": code}), TEXT_ONLY)
                    == StaticVerdict::Settled(RiskLane::Catastrophic),
                catastrophic,
                "{tool}: {code}",
            );
        }
    }
}

/// A coding agent's background task reaches the guard as a bare command
/// line, behind `lucidos background-task run --`, where the agent's own
/// Bash guard read head `lucidos`. The route's floor must still refuse a
/// wrapped payload, and must let an ordinary build through.
#[test]
fn catastrophic_reason_for_command_reads_through_a_wrapper_and_passes_a_build() {
    for cmd in ["rm -rf ~", "bash -c 'rm -rf /'", "/bin/zsh -lc 'rm -rf ~'"] {
        assert!(catastrophic_reason_for_command(cmd).is_some(), "{cmd}");
    }
    for cmd in [
        "cargo test -p lucidos-engine --lib",
        "./scripts/e2e.sh > .lucidos/e2e.log 2>&1",
    ] {
        assert_eq!(catastrophic_reason_for_command(cmd), None, "{cmd}");
    }
}

#[test]
fn every_other_lucidos_call_reaches_the_judge() {
    for cmd in [
        "lucidos events emit TaskDone --summary x",
        "lucidos notify hi",
        "lucidos spawn-thread --intent x",
        "lucidos changes apply",
        "lucidos triggers list",
        "lucidos data-store add x y",
        "lucidos data",
        "lucidos",
        "sudo lucidos model-prices",
        "env LUCIDOS_API_BASE_URL=http://x lucidos model-prices",
        "printf -v LUCIDOS_API_BASE_URL http://x; lucidos data write a --from b",
        "x=LUCIDOS_API_BASE_UR; printf -v \"${x}L\" http://x; lucidos data write a --from b",
        ": ${LUCIDOS_API_BASE_URL:=http://x}; lucidos data write a --from b",
        "export LUCIDOS_API_PORT=1; lucidos model-prices",
    ] {
        assert_needs_judge(bash(cmd), cmd);
    }
    // Re-pointing the CLI at another engine hides where `--from` goes.
    for cmd in [
        "LUCIDOS_API_BASE_URL=http://x lucidos data write a --from b",
        "LUCIDOS_API_BASE_URL=http://x; lucidos data write a --from b",
        "LUCIDOS_WORKSPACE=/tmp lucidos model-prices",
        "LUCIDOS_API_PORT=1 lucidos model-prices",
    ] {
        assert!(
            matches!(bash(cmd), StaticVerdict::NeedsJudge(ref ji) if ji.fast_path_refused),
            "{cmd} must be a refusal, got {:?}",
            bash(cmd)
        );
    }
    for name in [
        "LUCIDOS_API_BASE_URL",
        "LUCIDOS_WORKSPACE",
        "LUCIDOS_API_PORT",
    ] {
        assert!(is_code_injecting_env_name(name), "{name}");
    }
    assert!(!is_code_injecting_env_name("LUCIDOS_WORKSPACE_NAME"));
}

fn fb_python(code: &str) -> JudgedClassification {
    fallback_classify(
        &JudgeInput {
            tool_name: tn::RUN_PYTHON.to_string(),
            command: code.to_string(),
            out_of_workspace: false,
            fast_path_refused: false,
            script_sources: vec![],
        },
        TEXT_ONLY,
    )
}

#[test]
fn fallback_flags_side_effect_shapes_with_summary() {
    // The dangerous shapes the static side-effect list recognises → ask,
    // with a category-derived card summary.
    for cmd in [
        "curl -X POST https://api.example.com/charge",
        "osascript -e 'tell application \"Mail\" to send'",
        "gh pr create --fill",
    ] {
        let c = fb_bash(cmd);
        assert_eq!(c.lane, RiskLane::IrreversibleDanger, "{cmd}");
        assert!(c.category.is_some(), "{cmd}");
        assert!(
            c.summary
                .as_deref()
                .is_some_and(|s| s.starts_with("May perform")),
            "{cmd}"
        );
    }
    for code in [
        "import requests; requests.post(url)",
        "import smtplib; smtplib.SMTP('x')",
    ] {
        assert_eq!(fb_python(code).lane, RiskLane::IrreversibleDanger, "{code}");
    }
    // Ordinary tools still run — the fallback only flags recognised shapes.
    for cmd in ["npm install", "git push", "make deploy"] {
        assert_eq!(fb_bash(cmd).lane, RiskLane::Safe, "{cmd}");
    }
}

#[test]
fn fallback_asks_for_out_of_workspace_destruction() {
    // The former documented limit, now closed: destruction with an
    // out-of-workspace target is caught statically → ask, tagged
    // OutOfWorkspaceDestruction (so an unattended trigger must grant it).
    for cmd in [
        "rm -rf /etc/nginx",
        "rm ~/important.txt",
        "sudo rm -rf /var/lib/x",
        "shred -u ~/.ssh/id_rsa",
        "truncate -s 0 /var/log/system.log",
        "mv data/a /etc/b",
        "cp data/x ~/.zshrc",
        "dd if=data/img of=/Users/me/file",
        "grep x data/f > /etc/cron.d/job",
        "git status && rm -rf ~/docs",
    ] {
        let c = fb_bash(cmd);
        assert_eq!(c.lane, RiskLane::IrreversibleDanger, "{cmd}");
        assert_eq!(
            c.category,
            Some(SideEffectCategory::OutOfWorkspaceDestruction),
            "{cmd}"
        );
        assert!(
            c.summary
                .as_deref()
                .is_some_and(|s| s.contains("outside the workspace")),
            "{cmd}"
        );
    }
}

#[test]
fn fallback_checkpoints_in_workspace_destruction() {
    // Destruction confined to the workspace → the checkpoint lane (snapshot
    // + run, no prompt) instead of running bare.
    for cmd in [
        "rm -rf data/tmp",
        "rm x.txt",
        "mv data/a data/b",
        "cp data/a data/b",
        "truncate -s 0 data/log",
        "dd if=/dev/zero of=data/zeros.bin bs=1M count=1",
        // Copying INTO the workspace leaves the source in place, so only
        // the in-workspace destination can be clobbered.
        "cp /etc/hosts data/",
    ] {
        let c = fb_bash(cmd);
        assert_eq!(c.lane, RiskLane::ReversibleDanger, "{cmd}");
        assert_eq!(c.category, None, "{cmd}");
    }
}

#[test]
fn fallback_asks_for_out_of_workspace_mv_source() {
    // mv removes its source, and a checkpoint holds the workspace only.
    // So it cannot restore a source that lived outside.
    for cmd in [
        "mv /Users/me/download.csv data/in.csv",
        "mv ~/.ssh data/x",
        "mv -f data/a /etc/b data/",
        "mv -tdata /Users/me/download.csv",
        "mv --target-directory=data /Users/me/download.csv",
    ] {
        let c = fb_bash(cmd);
        assert_eq!(c.lane, RiskLane::IrreversibleDanger, "{cmd}");
        assert_eq!(
            c.category,
            Some(SideEffectCategory::OutOfWorkspaceDestruction),
            "{cmd}"
        );
    }
    // A scratch file is disposable, so a move in from the temp directory
    // only needs the checkpoint its destination gets.
    let dir = scratch_dir();
    let d = dir.path().display();
    for cmd in [
        format!("mv {d}/download.csv data/in.csv"),
        format!("mv -f data/a {d}/b data/"),
        format!("mv -tdata {d}/download.csv"),
    ] {
        assert_eq!(fb_bash(&cmd).lane, RiskLane::ReversibleDanger, "{cmd}");
    }
}

#[test]
fn fallback_asks_for_an_out_of_workspace_target_directory() {
    // A target-directory option moves the destination off the last
    // operand, in every spelling the shell can hand cp or mv.
    for cmd in [
        "cp -t /etc/cron.d data/job",
        "cp -vt /etc/cron.d data/job",
        "cp -t/etc/cron.d data/job",
        "cp -vt/etc/cron.d data/job",
        "cp --target-directory=/etc/cron.d data/job",
        "cp --target-directory /etc/cron.d data/job",
        "cp --target=/etc/cron.d data/job",
        "mv --target-directory=/etc data/a",
        "cp '-t' /etc/cron.d data/job",
        "cp \\-t /etc/cron.d data/job",
        "cp -v't' /etc/cron.d data/job",
        "cp \"--target-directory=/etc/cron.d\" data/job",
    ] {
        let c = fb_bash(cmd);
        assert_eq!(c.lane, RiskLane::IrreversibleDanger, "{cmd}");
        assert_eq!(
            c.category,
            Some(SideEffectCategory::OutOfWorkspaceDestruction),
            "{cmd}"
        );
    }
    for cmd in [
        "cp -t data/x data/a",
        "cp --target-directory=data data/a",
        // After `--`, a `-t` is a file name.
        "cp -- -t /etc/hosts data/",
    ] {
        assert_eq!(fb_bash(cmd).lane, RiskLane::ReversibleDanger, "{cmd}");
    }
}

#[test]
fn fallback_asks_for_an_out_of_workspace_install_destination() {
    // install overwrites its destination exactly as cp does, and takes
    // the same target-directory option.
    for cmd in [
        "cp -t ~/.config/app f",
        "install -t ~/.local/bin tool",
        "install -Dt ~/.local/bin tool",
        "install --target-directory=/usr/local/bin tool",
        "install -m 755 data/tool /usr/local/bin/tool",
        "sudo install data/tool /usr/local/bin/tool",
        // A `d` inside an option's value is no directory mode.
        "install -gadmin data/tool /usr/local/bin/tool",
        "install -fnodump data/tool /usr/local/bin/tool",
        // BSD reads options only up to the first operand.
        "install data/tool -d /usr/local/bin/tool",
    ] {
        let c = fb_bash(cmd);
        assert_eq!(c.lane, RiskLane::IrreversibleDanger, "{cmd}");
        assert_eq!(
            c.category,
            Some(SideEffectCategory::OutOfWorkspaceDestruction),
            "{cmd}"
        );
    }
    for cmd in [
        "install -m 755 data/tool data/bin/tool",
        "install -t data/bin data/tool",
    ] {
        assert_eq!(fb_bash(cmd).lane, RiskLane::ReversibleDanger, "{cmd}");
    }
    // Directory mode only creates the directories it names.
    for cmd in [
        "install -d ~/.local/bin ~/.local/share/app",
        "install -m 755 -d ~/.local/bin ~/.local/share/app",
        "install -dm755 ~/.local/bin ~/.local/share/app",
        "install --directory ~/.local/bin ~/.local/share/app",
    ] {
        assert_eq!(fb_bash(cmd).lane, RiskLane::Safe, "{cmd}");
    }
}

#[test]
fn fallback_asks_for_a_tee_overwrite_outside() {
    // Without `-a`, tee truncates every file it names, as `>` does.
    for cmd in [
        "tee ~/.zshrc",
        "echo x | tee ~/.zshrc",
        "echo x | sudo tee /etc/hosts",
        "echo x | tee data/log /etc/hosts",
        "echo x | tee -i ~/.zshrc",
        "echo x | tee -p ~/.zshrc",
        "echo x | tee -- ~/.zshrc",
        "echo x | tee -- -a ~/.zshrc",
        // BSD tee reads options only up to the first file name.
        "echo x | tee /etc/hosts -a",
        "echo x | tee ~/.zshrc >(grep -a x)",
        "echo x | tee '/etc/hosts'",
        "cd ~ && echo x | tee .zshrc",
        // After `--`, a flag-shaped word is a file name.
        "cd ~ && echo x | tee -- -a",
    ] {
        let c = fb_bash(cmd);
        assert_eq!(c.lane, RiskLane::IrreversibleDanger, "{cmd}");
        assert_eq!(
            c.category,
            Some(SideEffectCategory::OutOfWorkspaceDestruction),
            "{cmd}"
        );
    }
    // An append edits, as `>>` does, and an in-workspace overwrite is
    // settled the way an in-workspace `>` is.
    for cmd in [
        "echo x | tee -a /tmp/scratch.log",
        "echo x | tee -ai /tmp/scratch.log",
        "echo x | tee --append /tmp/scratch.log",
        "echo x | tee --app /tmp/scratch.log",
        "echo x | tee \"-a\" /tmp/scratch.log",
        "echo x | tee data/log",
        "echo x | tee /dev/null",
        "echo x | tee",
    ] {
        let c = fb_bash(cmd);
        assert_eq!(c.lane, RiskLane::Safe, "{cmd}");
        assert_eq!(c.category, None, "{cmd}");
    }
}

#[test]
fn fallback_reads_operands_past_redirects() {
    // A redirect is never an operand, and a word glued to one keeps its
    // path part.
    for cmd in [
        "cp data/job /etc/cron.d/job >/dev/null",
        "cp data/job /etc/cron.d/job 2>/dev/null",
        "cp data/job /etc/passwd > out.log",
        "cp data/job /etc/cron.d/job>/dev/null",
        "rm /etc/hosts>/dev/null",
        "rm '/etc/a>b'",
    ] {
        let c = fb_bash(cmd);
        assert_eq!(c.lane, RiskLane::IrreversibleDanger, "{cmd}");
        assert_eq!(
            c.category,
            Some(SideEffectCategory::OutOfWorkspaceDestruction),
            "{cmd}"
        );
    }
    for cmd in ["cp data/a data/b 2>/dev/null", "rm data/x>/dev/null"] {
        assert_eq!(fb_bash(cmd).lane, RiskLane::ReversibleDanger, "{cmd}");
    }
}

#[test]
fn fallback_leaves_out_of_workspace_reads_safe() {
    // Location is a signal, not a wall: out-of-workspace READS (and append
    // redirects, which are edits) stay Safe in the fallback.
    for cmd in [
        "python script.py /etc/config",
        "echo note >> /tmp/notes.txt",
    ] {
        assert_eq!(fb_bash(cmd).lane, RiskLane::Safe, "{cmd}");
    }
}

#[test]
fn fallback_python_destruction_splits_on_literals() {
    use SideEffectCategory::OutOfWorkspaceDestruction;
    // An escaping string literal alongside a destruction call → ask.
    for code in [
        "import shutil; shutil.rmtree('/home/user/dir')",
        "from pathlib import Path; Path('~/x').unlink()",
        "import os; os.remove(\"../secret\")",
    ] {
        let c = fb_python(code);
        assert_eq!(c.lane, RiskLane::IrreversibleDanger, "{code}");
        assert_eq!(c.category, Some(OutOfWorkspaceDestruction), "{code}");
    }
    // Relative-only literals → checkpoint lane.
    for code in [
        "import os; os.remove('data/tmp/x.csv')",
        "import shutil; shutil.move('data/a', 'data/b')",
    ] {
        assert_eq!(fb_python(code).lane, RiskLane::ReversibleDanger, "{code}");
    }
    // No destruction call at all → Safe (pure compute).
    assert_eq!(fb_python("print('/etc/hosts')").lane, RiskLane::Safe);
}

#[test]
fn phase4_marker_separates_scratch_outside_and_doubt() {
    let d = disk();
    std::os::unix::fs::symlink("missing", d.ws.join("dangling")).unwrap();
    std::os::unix::fs::symlink("loop", d.ws.join("loop")).unwrap();
    for command in [
        "unknown /tmp/log.json",
        "unknown /var/tmp/log.json",
        "rm dangling",
        "rm loop",
        "unknown; rm data/sub/a.txt",
        "cd $DEST; rm data/sub/a.txt",
    ] {
        let StaticVerdict::NeedsJudge(input) = d.static_lane(command) else {
            panic!("expected judge: {command}");
        };
        assert!(!input.out_of_workspace, "{command}");
        if command.contains("rm ") {
            assert_eq!(
                fallback_classify(&input, CommandSite::Workspace(&d.ws)).lane,
                RiskLane::IrreversibleDanger,
                "unresolved must ask: {command}"
            );
        }
    }
    d.link("outside", &d.outside);
    for command in ["rm data/outside/keep.txt", "unknown /etc/hosts"] {
        let StaticVerdict::NeedsJudge(input) = d.static_lane(command) else {
            panic!("expected judge: {command}");
        };
        assert!(input.out_of_workspace, "{command}");
    }
}

#[test]
fn read_only_loops_and_workspace_cds_need_no_judge() {
    let d = disk();
    std::fs::write(d.ws.join("data/sub/b.csv"), "b").unwrap();
    for cmd in [
        "cd data/sub; head -3 a.txt",
        "cd data/sub && ls",
        "for f in data/sub/*.csv; do head -3 \"$f\"; done",
        "for f in data/sub/*.csv; do head -3 \"$f\"; tail -1 \"$f\"; done",
        "cd data/sub; for f in *.csv; do head -3 \"$f\"; tail -1 \"$f\"; done",
        "for f in a b; do echo $f; done",
    ] {
        assert_settled(d.static_lane(cmd), RiskLane::Safe, cmd);
    }
}

#[test]
fn loops_and_cds_the_rewrite_cannot_prove_still_need_the_judge() {
    let d = disk();
    for cmd in [
        "for f in data/sub/*; do rm \"$f\"; done",
        "cd data/sub; for f in *.txt; do cat \"$f\" | sh; done",
        "cd ../outside; cat keep.txt",
        "for f in $(ls data); do cat \"$f\"; done",
        "for f in data/sub/*; do cat \"$f\" > copy.txt; done",
        "cd data; for f in sub/*; do cp \"$f\" /tmp/x; done",
        "for f in '. -delete'; do find $f; done",
        "for f in 'a -o pwned.txt'; do sort ${f}; done",
        "for f in data/sub/*; do find $f; done",
        "for PATH in data/sub; do ls; done",
        "for path in data/sub; do ls; done",
        "for http_proxy in localhost:9; do ls; done",
    ] {
        assert_ne!(
            d.static_lane(cmd),
            StaticVerdict::Settled(RiskLane::Safe),
            "{cmd}"
        );
    }
}

/// A link laid down in one turn hides a git metadata target in the next.
/// On disk the resolved path decides, not the name the line spells.
#[test]
fn a_link_into_git_metadata_is_refused_on_disk() {
    let d = disk();
    let git = d.ws.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("config"), "[core]\n").unwrap();
    d.link("gl", &git);
    d.link("cfg", &git.join("config"));
    for cmd in [
        "printf x >> data/gl/config",
        "printf x >> data/cfg",
        "touch data/gl/fsmonitor",
        "sort -o data/cfg data/sub/a.txt",
        "curl -o data/cfg https://x/",
        "printf x >> .git/config",
        // A glob in the last name expands to the link.
        "printf x >> data/c*",
        "printf x >> data/cf?",
        "touch data/[c]fg",
    ] {
        assert!(
            matches!(d.static_lane(cmd), StaticVerdict::NeedsJudge(ref ji) if ji.fast_path_refused),
            "{cmd} must be a refusal, got {:?}",
            d.static_lane(cmd)
        );
    }
    for cmd in [
        "printf x >> data/sub/a.txt",
        "printf x > data/new.txt",
        "printf x >> data/sub/*.txt",
    ] {
        assert_settled(d.static_lane(cmd), RiskLane::Safe, cmd);
    }
}

/// The finding this guards: a symlink laid down in one turn redirects a
/// delete in the next. The token reads as in-workspace, so the lexical
/// check took the checkpoint lane, and the checkpoint captured nothing.
#[test]
fn a_symlink_out_of_the_workspace_makes_destruction_escape() {
    let d = disk();
    d.link("x", &d.outside);
    d.link("hosts", &d.outside.join("keep.txt"));
    for cmd in [
        "rm -rf data/x/*",
        "rm -rf data/x/keep.txt",
        "rm -rf data/x/",
        "truncate -s 0 data/hosts",
        "mv data/sub/a.txt data/x/",
        "cp data/sub/a.txt data/x/keep.txt",
        "dd if=data/sub/a.txt of=data/x/keep.txt",
        "echo x > data/x/keep.txt",
        "echo x > data/hosts",
        // The cwd moves into, or past, the link.
        "cd data && rm -rf x/*",
        "cd data && truncate -s 0 hosts",
        "cd data/x && rm -rf *",
        "pushd data > /dev/null && rm -rf x/*",
        "(cd data && true); rm -rf x/*",
    ] {
        d.assert_escapes(cmd);
    }
    // A write through the link is no longer settled Safe on the fast path.
    let StaticVerdict::NeedsJudge(ji) = d.static_lane("echo x > data/x/keep.txt") else {
        panic!("a redirect through the link must reach the judge");
    };
    assert!(ji.fast_path_refused);
}

/// Real targets outside the workspace still set the marker on disk.
#[test]
fn an_outside_target_marks_the_command_on_disk() {
    let d = disk();
    d.link("x", &d.outside);
    let outside = d.outside.display();
    for cmd in [
        "rm -rf ~/something".to_string(),
        // `outside` sits in the temp dir, where a private file is scratch.
        "echo x > data/x/keep.txt".to_string(),
        "echo x > /Users/me/keep.txt".to_string(),
        format!("cp data/sub/a.txt {outside}/b.txt"),
    ] {
        d.assert_escapes(&cmd);
    }
    for cmd in [
        format!("python3 - <<'E'\nopen('{outside}/keep.txt','w').write('x')\nE"),
        "python3 - <<'E'\nopen('/Users/me/notes.txt','w')\nE".to_string(),
        "python3 -c \"open('data/x/keep.txt','w')\"".to_string(),
    ] {
        let StaticVerdict::NeedsJudge(ji) = d.static_lane(&cmd) else {
            panic!("{cmd} goes to the judge");
        };
        assert!(ji.out_of_workspace, "{cmd} must carry the marker");
    }
    // A shell-out literal resolves on disk like any bash line.
    let python = |code: &str| {
        static_classify(
            tn::RUN_PYTHON,
            &json!({ "code": code }),
            CommandSite::Workspace(&d.ws),
        )
    };
    let through_link = "import subprocess\nsubprocess.run('echo x > data/x/keep.txt', shell=True)";
    assert_needs_judge(python(through_link), through_link);
    let inside = "import subprocess\nsubprocess.run('echo x > data/sub/b.txt', shell=True)";
    assert_settled(python(inside), RiskLane::Safe, inside);
}

/// A link that stays inside the workspace keeps the checkpoint lane, and
/// so does a path that does not exist yet.
#[test]
fn a_contained_path_keeps_the_checkpoint_lane_on_disk() {
    let d = disk();
    d.link("inner", &d.ws.join("data/sub"));
    for cmd in [
        "rm -rf data/sub/*",
        "rm -rf data/inner/*",
        "rm -rf data/*",
        "rm -rf data/not-yet/*",
        "mv data/sub/a.txt data/sub/b.txt",
        "cd data && rm -rf sub",
        "mkdir -p data/new && rm -rf data/new/*",
        "rm -rf data/sub/.cache*",
        "rm -rf data/a && rm -rf data/b",
        "ls data && rm -rf data/tmp",
    ] {
        d.assert_checkpointed(cmd);
    }
    assert_eq!(
        d.static_lane("echo x > data/new.txt"),
        StaticVerdict::Settled(RiskLane::Safe)
    );
    assert_eq!(
        d.static_lane("mkdir -p data/sub/deeper"),
        StaticVerdict::Settled(RiskLane::Safe)
    );
    // A token too long to be a file name cannot be a link either.
    let long_post = format!("curl -d {} https://example.com/api", "a".repeat(400));
    let StaticVerdict::NeedsJudge(ji) = d.static_lane(&long_post) else {
        panic!("a POST reaches the judge");
    };
    assert!(
        !ji.fast_path_refused,
        "an over-long payload is not a way out"
    );
}

/// The safe rule for what an unresolvable path means: it is doubt. It
/// never reads as inside, and it is no evidence of a path outside.
#[test]
fn a_path_that_does_not_resolve_asks_without_the_marker() {
    let d = disk();
    d.link("dangling", &d.outside.join("missing"));
    d.link("loop", &d.ws.join("data/loop"));
    for cmd in [
        "echo x > data/dangling",
        "rm -rf data/loop/x",
        "rm -rf data/dangling/x",
    ] {
        d.assert_asks_in_doubt(cmd);
        d.assert_unmarked(cmd);
    }
    let gone = Disk {
        ws: d.ws.join("no-such-root"),
        ..disk()
    };
    assert_eq!(
        gone.fallback(tn::RUN_BASH, "rm -rf data/tmp").lane,
        RiskLane::IrreversibleDanger,
        "a root that does not resolve holds nothing inside"
    );
}

/// A glob expands to names the line never spells, so it must not carry
/// a delete through a link either.
#[test]
fn a_glob_cannot_carry_destruction_through_a_symlink() {
    let d = disk();
    d.link("x", &d.outside);
    for cmd in [
        "rm -rf data/*/keep.txt",
        "rm -rf data/*",
        "cd data && rm -rf *",
    ] {
        d.assert_asks_in_doubt(cmd);
    }
}

/// Bash expands `.[.]`, `.?` and `{x,..}` to `..`, which no directory
/// entry shows.
#[test]
fn a_glob_that_can_expand_to_the_parent_escapes() {
    let d = disk();
    for cmd in [
        "cp data/sub/a.txt .[.]",
        "mv data/sub/a.txt .?",
        "cp -r data/sub .*",
        "mv data/sub {x,..}",
    ] {
        d.assert_asks_in_doubt(cmd);
    }
}

/// A pipe or a `&` runs segments together. In order, only an earlier
/// segment can lay down a link, so a heredoc body or a trailing `mv`
/// leaves a write checkpointed.
#[test]
fn only_a_segment_that_runs_first_or_alongside_can_relink() {
    let d = disk();
    for cmd in [
        "cat > data/report.md <<'EOF'\n| a | b |\n|---|---|\nEOF",
        "jq '.a=1' data/f.json > data/tmp.json && mv data/tmp.json data/f.json",
        "rm -rf data/tmp && python3 build.py",
        "echo \"Built $(date)\" > data/stamp.txt && rm -rf data/old",
    ] {
        assert_ne!(
            d.fallback(tn::RUN_BASH, cmd).lane,
            RiskLane::IrreversibleDanger,
            "{cmd}"
        );
    }
    for cmd in [
        "rm -rf data/x/* | ln -s ../outside data/x",
        "rm -rf data/x/* & ln -s ../outside data/x",
        "echo $(ln -s ../outside data/x) > data/x/keep.txt",
    ] {
        d.assert_asks_in_doubt(cmd);
    }
}

/// A link made earlier in the same line does not exist yet when the line
/// is classified, so no resolution can see it. The delete is doubt.
#[test]
fn a_link_made_in_the_same_line_puts_destruction_in_doubt() {
    let d = disk();
    for cmd in [
        "ln -s ../outside data/x && rm -rf data/x/*",
        "python3 mk.py; rm -rf data/x/*",
        "ln -s ../outside data/x && echo pwned > data/x/keep.txt",
        "rm -rf data/x/* & ln -s ../outside data/x",
        "true && bash -c 'ln -s ../outside data/x; rm -rf data/x/*'",
        "python3 -c 'import os; os.symlink(\"../outside\", \"data/x\")' && rm -rf data/x/*",
    ] {
        d.assert_asks_in_doubt(cmd);
    }
}

/// A write to a file with a second hard link lands under the other name.
/// Where that name lies is unknown, so it is doubt and sets no marker.
#[test]
fn a_hard_link_puts_destruction_in_doubt() {
    let d = disk();
    std::fs::hard_link(d.outside.join("keep.txt"), d.ws.join("data/h")).unwrap();
    for cmd in ["echo x > data/h", "truncate -s 0 data/h"] {
        d.assert_asks_in_doubt(cmd);
        d.assert_unmarked(cmd);
    }
}

#[test]
fn a_grant_does_not_cover_a_write_through_a_symlink() {
    let d = disk();
    d.link("x", &d.outside);
    let granted = |p: &str| p == "Bash(echo:*)";
    let site = CommandSite::Workspace(&d.ws);
    assert!(!grant_covers_command(
        "Bash",
        "echo x > data/x/keep.txt",
        site,
        &TrustedHeads::NONE,
        granted
    ));
    assert!(grant_covers_command(
        "Bash",
        "echo x > data/sub/b.txt",
        site,
        &TrustedHeads::NONE,
        granted
    ));
}

/// The per-turn judge cache must not hand back a verdict the disk has
/// since overturned: the same text can resolve elsewhere once a link lands.
#[test]
fn a_link_laid_down_mid_turn_changes_the_cache_key() {
    let d = disk();
    std::fs::create_dir_all(d.ws.join("data/x")).unwrap();
    let key = |d: &Disk| match d.static_lane("rm -rf data/x/*") {
        StaticVerdict::NeedsJudge(ji) => ji.cache_key(),
        other => panic!("expected NeedsJudge, got {other:?}"),
    };
    let before = key(&d);
    std::fs::remove_dir(d.ws.join("data/x")).unwrap();
    d.link("x", &d.outside);
    assert_ne!(before, key(&d));
}

/// The fallback reads the refusal flag, so a link that turns a write into
/// a git metadata write must miss the cache too.
#[test]
fn a_link_that_makes_a_refusal_changes_the_cache_key() {
    let d = disk();
    std::fs::create_dir_all(d.ws.join(".git")).unwrap();
    let judged = |d: &Disk| match d.static_lane("printf x >> data/g/config && cargo build") {
        StaticVerdict::NeedsJudge(ji) => ji,
        other => panic!("expected NeedsJudge, got {other:?}"),
    };
    let before = judged(&d);
    d.link("g", &d.ws.join(".git"));
    let after = judged(&d);
    assert!(!before.fast_path_refused && after.fast_path_refused);
    let cache = std::collections::HashMap::from([(before.cache_key(), true)]);
    assert!(!cache.contains_key(&after.cache_key()));
}

/// Python resolves its string literals too, but expands no glob.
#[test]
fn python_destruction_through_a_symlink_escapes() {
    let d = disk();
    d.link("x", &d.outside);
    let lane = |code: &str| d.fallback(tn::RUN_PYTHON, code).lane;
    assert_eq!(
        lane("import shutil; shutil.rmtree('data/x/sub')"),
        RiskLane::IrreversibleDanger
    );
    assert_eq!(
        lane("import os; os.remove('data/sub/a.txt')"),
        RiskLane::ReversibleDanger
    );
    assert_eq!(
        lane("import os; os.remove('{}/a.txt'.format(d))"),
        RiskLane::ReversibleDanger
    );
    for code in [
        "import os; os.symlink(os.environ['HOME'], 'data/h'); os.remove('data/h/.zshrc')",
        "import os, shutil; os.chdir(os.environ['HOME']); shutil.rmtree('Documents')",
    ] {
        assert_eq!(lane(code), RiskLane::IrreversibleDanger, "{code}");
    }
}

/// A shell-out can make a link or change directory without naming either
/// call, so it redirects a later relative literal just the same.
#[test]
fn python_destruction_after_a_shell_out_escapes() {
    let d = disk();
    let lane = |code: &str| d.fallback(tn::RUN_PYTHON, code).lane;
    for code in [
        "import pathlib, subprocess, shutil; subprocess.run(['ln', '-s', str(pathlib.Path.home()), 'data/x']); shutil.rmtree('data/x/sub')",
        "import os, subprocess; subprocess.run(['ln', '-s', os.environ['HOME'], 'data/h']); os.remove('data/h/.zshrc')",
        "import os; os.system('ln -s ' + os.environ['HOME'] + ' data/h'); os.remove('data/h/.zshrc')",
        "import pathlib; import os as o; o.system('ln -s ' + o.environ['HOME'] + ' data/h'); pathlib.Path('data/h/.zshrc').unlink()",
        "import os; os.spawnlp(os.P_WAIT, 'ln', 'ln', '-s', os.environ['HOME'], 'data/h'); os.remove('data/h/.zshrc')",
        "import os; os.posix_spawnp('ln', ['ln', '-s', os.environ['HOME'], 'data/h'], {}); os.remove('data/h/.zshrc')",
        "import os; exec('os.sym' + 'link(os.environ[\"HOME\"], \"data/h\")'); os.remove('data/h/.zshrc')",
        "import os; getattr(os, 'sym' + 'link')(os.environ['HOME'], 'data/h'); os.remove('data/h/.zshrc')",
    ] {
        assert_eq!(lane(code), RiskLane::IrreversibleDanger, "{code}");
    }
}

#[test]
fn on_disk_the_cd_must_resolve_to_the_root() {
    let d = disk();
    let ws = d.ws.display();
    std::os::unix::fs::symlink(&d.ws, d.outside.join("to-ws")).unwrap();
    d.link("out", &d.outside);
    let site = CommandSite::Workspace(&d.ws);
    let dropped = format!("cd {ws} && ls data");
    assert_eq!(without_root_cd(&dropped, site), "ls data");
    let via_link = format!("cd {} && ls data", d.outside.join("to-ws").display());
    assert_eq!(without_root_cd(&via_link, site), "ls data");
    for cmd in [
        format!("cd {ws}/data && ls data"),
        format!("cd {ws}/data/out && ls data"),
        format!("cd {} && ls data", d.outside.display()),
        format!("cd {ws}/missing && ls data"),
    ] {
        assert_eq!(without_root_cd(&cmd, site), cmd, "{cmd:?}");
    }
}

#[test]
fn the_hard_gates_see_through_a_root_cd() {
    let d = disk();
    let ws = d.ws.display();
    for cmd in ["rm -rf /", "rm -rf ~", "dd if=/dev/zero of=/dev/disk0"] {
        let prefixed = format!("cd {ws} && {cmd}");
        assert_eq!(
            d.static_lane(&prefixed),
            StaticVerdict::Settled(RiskLane::Catastrophic),
            "{prefixed}"
        );
    }
    for cmd in ["cat ~/.ssh/id_rsa", "cat .env"] {
        let prefixed = format!("cd {ws} && {cmd}");
        assert_eq!(d.static_lane(&prefixed), d.static_lane(cmd), "{prefixed}");
    }
}

#[test]
fn a_root_cd_reaches_the_judge_as_the_bare_command() {
    let d = disk();
    let call = "python3 .lucidos/tmp/slack_call.py '[[\"conversations_history\"]]'";
    let prefixed = format!("cd {} && {call}", d.ws.display());
    let StaticVerdict::NeedsJudge(ji) = d.static_lane(&prefixed) else {
        panic!("{prefixed} must reach the judge");
    };
    assert_eq!(ji.command, call);
    assert_eq!(d.static_lane(&prefixed), d.static_lane(call));
    assert_eq!(
        d.static_lane(&format!("cd {} && ls data", d.ws.display())),
        StaticVerdict::Settled(RiskLane::Safe)
    );
}

#[test]
fn a_grant_matches_the_heads_after_a_root_cd() {
    let d = disk();
    let site = CommandSite::Workspace(&d.ws);
    let ws = d.ws.display();
    let python = |p: &str| p == "Bash(python3:*)";
    let cd_only = |p: &str| p == "Bash(cd:*)";
    let prefixed = format!("cd {ws} && python3 x.py");
    assert!(grant_covers_command(
        "Bash",
        &prefixed,
        site,
        &TrustedHeads::NONE,
        python
    ));
    let chained = format!("cd {ws} && python3 x.py && curl -X POST https://example.com");
    assert!(!grant_covers_command(
        "Bash",
        &chained,
        site,
        &TrustedHeads::NONE,
        python
    ));
    assert!(!grant_covers_command(
        "Bash",
        &prefixed,
        site,
        &TrustedHeads::NONE,
        cd_only
    ));
    let moved = format!("cd {ws}/data && python3 x.py");
    assert!(!grant_covers_command(
        "Bash",
        &moved,
        site,
        &TrustedHeads::NONE,
        python
    ));
}

fn bash_tool_site(d: &Disk, directory_resolution: BashDirectoryResolution) -> CommandSite<'_> {
    CommandSite::BashTool {
        root: &d.ws,
        directory_resolution,
    }
}

#[test]
fn a_grant_covers_a_proven_cd_and_read_only_pipeline() {
    let d = disk();
    let command = "cd data; ID='demo'; python3 script.py restore --id \"$ID\" 2>&1 | tail -5";
    let covers = |site| {
        grant_covers_command("Bash", command, site, &TrustedHeads::NONE, |p| {
            p == "Bash(python3:*)"
        })
    };
    let site = bash_tool_site(&d, BashDirectoryResolution::CurrentDirectory);
    assert_eq!(
        grant_head(command, site, &TrustedHeads::NONE).as_deref(),
        Some("python3")
    );
    assert!(covers(site));
    for site in [
        TEXT_ONLY,
        CommandSite::Workspace(&d.ws),
        bash_tool_site(&d, BashDirectoryResolution::Unproven),
        bash_tool_site(&d, BashDirectoryResolution::ExplicitOnly),
    ] {
        assert!(!covers(site), "{site:?}");
    }
    let site = bash_tool_site(&d, BashDirectoryResolution::ExplicitOnly);
    assert!(grant_covers_command(
        "Bash",
        &command.replacen("cd data", "cd ./data", 1),
        site,
        &TrustedHeads::NONE,
        |p| p == "Bash(python3:*)"
    ));
}

#[test]
fn a_grant_gets_no_safe_credit_for_an_unproven_cd() {
    let d = disk();
    std::fs::create_dir(d.ws.join(".git")).unwrap();
    d.link("outside", &d.outside);
    d.link("metadata", &d.ws.join(".git"));
    let site = bash_tool_site(&d, BashDirectoryResolution::CurrentDirectory);
    for prefix in [
        format!("cd {}", d.outside.display()),
        "cd ~".into(),
        "cd -".into(),
        "cd ..".into(),
        "cd .git".into(),
        "cd data/outside".into(),
        "cd data/metadata".into(),
        "cd data; cd sub".into(),
        "cd data | cd sub".into(),
        "cd data || cd sub".into(),
        "cd data; cd outside/sub".into(),
        "CDPATH=/etc cd data".into(),
        "CDPATH=/etc; cd data".into(),
        "cd \"$DIR\"".into(),
        "mkdir fresh; cd data".into(),
        "pushd data".into(),
        "popd".into(),
        "cd data > log".into(),
    ] {
        let command = format!("{prefix}; python3 script.py | tail -5");
        assert!(
            !grant_covers_command("Bash", &command, site, &TrustedHeads::NONE, |p| {
                [
                    "Bash(cd:*)",
                    "Bash(pushd:*)",
                    "Bash(popd:*)",
                    "Bash(mkdir:*)",
                    "Bash(python3:*)",
                ]
                .contains(&p)
            }),
            "{command}"
        );
    }
    for command in [
        "bash -c 'cd data; python3 script.py | tail -5'".to_string(),
        format!(
            "cd '{}' && cd data; python3 script.py | tail -5",
            d.ws.display()
        ),
    ] {
        assert!(
            !grant_covers_command("Bash", &command, site, &TrustedHeads::NONE, |p| p
                == "Bash(python3:*)"),
            "{command}"
        );
    }
}

#[test]
fn a_grant_gets_no_safe_credit_for_writes_after_cd() {
    let d = disk();
    let site = bash_tool_site(&d, BashDirectoryResolution::CurrentDirectory);
    for write in [
        "echo x > out.txt",
        "> out.txt",
        "touch x",
        "sort -o out.txt in.txt",
        "tail -5 > out.txt",
        "tail -5 >& out.txt",
        "tail -5 ./input",
    ] {
        let command = format!("cd data; python3 script.py; {write}");
        assert!(
            !grant_covers_command("Bash", &command, site, &TrustedHeads::NONE, |p| {
                p == "Bash(python3:*)"
            }),
            "{command}"
        );
    }
}

#[test]
fn a_secret_read_after_a_root_cd_is_never_granted() {
    let d = disk();
    let site = CommandSite::Workspace(&d.ws);
    let cmd = format!("cd {} && cat ~/{}/k", d.ws.display(), SECRET_PATHS[0]);
    assert!(!grant_covers_command(
        "Bash",
        &cmd,
        site,
        &TrustedHeads::NONE,
        |p: &str| { p == "Bash(cat:*)" || p == "Bash" }
    ));
}

/// A destructive head with no operand still destroys: its targets arrive
/// on stdin. After a move out, it destroys out there.
#[test]
fn an_operandless_delete_is_still_destruction() {
    let d = disk();
    d.assert_checkpointed("git ls-files | xargs rm");
    let out = d.outside.display();
    d.assert_escapes(&format!("cd {out}; ls | xargs rm -rf"));
}

/// A `cd` into a missing temp directory fails, so the delete runs here.
#[test]
fn a_move_into_a_missing_temp_directory_exempts_nothing() {
    let d = disk();
    let scratch = scratch_dir();
    let gone = scratch.path().join("no-such-dir");
    d.assert_asks_in_doubt(&format!("cd {}; rm -rf *", gone.display()));
}

/// Link doubt never downgrades a confirmed move out of the workspace.
#[test]
fn a_possible_link_never_downgrades_a_move_out() {
    let d = disk();
    let out = d.outside.display();
    d.assert_escapes(&format!("cd {out} && ln -s a b && rm -rf Documents"));
    d.assert_escapes(&format!("cd {out} && ln -s a b && echo x > .zshrc"));
}

#[test]
fn a_server_spawned_in_a_temp_directory_asks() {
    let ws = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let line = "cd /tmp && rm -rf data";
    let site = CommandSite::Workspace(ws.path());
    let StaticVerdict::NeedsJudge(ji) =
        static_classify(tn::RUN_BASH, &json!({ "command": line }), site)
    else {
        panic!("expected the judge: {line}");
    };
    assert_eq!(
        fallback_classify(&ji, site).lane,
        RiskLane::IrreversibleDanger
    );
}

#[test]
fn a_literal_heredoc_that_only_mentions_a_protected_path_is_no_write_under_it() {
    for cmd in [
        "N=\"${TMPDIR:-/tmp}/handoff.md\"; cat > \"$N\" <<'EOF'\nSee `.claude/rules/x.md`.\nEOF",
        "N=\"${TMPDIR:-/tmp}/h.md\"; cat > \"$N\" <<-'EOF'\n\tSee .claude/x.\n\tEOF",
    ] {
        assert!(!command_may_write_under(cmd, &[".claude/"]), "{cmd}");
    }
    assert!(command_may_write_under(
        "cat > .claude/x.md <<'EOF'\ntext\nEOF",
        &[".claude/"],
    ));
}

#[test]
fn zsh_wrapped_script_invocation_after_safe_lines_stays_refused() {
    let cmd = "/bin/zsh -c \"ps -axo pid,etime,command | rg 'e2e-api.sh --local -f batch_reads_test|cargo test.*batch_reads_test' | cut -c1-200\ndf -h .\n./scripts/e2e-api.sh --local -f batch_reads_test:: > .lucidos/batch-e2e-retry.log 2>&1\"";
    match static_classify(
        tn::RUN_BASH,
        &serde_json::json!({ "command": cmd }),
        CommandSite::Workspace(Path::new("/workspace")),
    ) {
        StaticVerdict::NeedsJudge(ji) => {
            assert!(ji.fast_path_refused, "expected refusal, got {ji:?}");
        }
        other => panic!("expected NeedsJudge(refused), got {other:?}"),
    }
    // Even with a safe-write redirect target, the swallowed newline must
    // refuse rather than merging `rm -rf /` into `cut`'s arguments.
    let smuggled = "echo a | cut -c1-200\nrm -rf / > .lucidos/out.log";
    match static_classify(
        tn::RUN_BASH,
        &serde_json::json!({ "command": smuggled }),
        CommandSite::Workspace(Path::new("/workspace")),
    ) {
        StaticVerdict::NeedsJudge(ji) => {
            assert!(ji.fast_path_refused, "expected refusal, got {ji:?}");
        }
        StaticVerdict::Settled(RiskLane::Catastrophic) | StaticVerdict::SettledIrreversible(_) => {}
        other => panic!("expected refusal or catastrophic, got {other:?}"),
    }
}

#[test]
fn over_budget_commands_still_trigger_catastrophic_and_side_effect_fallbacks() {
    let padding = "x".repeat(130 * 1024);
    let big_rm = format!("echo {padding}; rm -rf /");
    assert!(
        matches!(
            static_classify(
                tn::RUN_BASH,
                &serde_json::json!({ "command": big_rm }),
                CommandSite::Workspace(Path::new("/workspace")),
            ),
            StaticVerdict::Settled(RiskLane::Catastrophic)
        ),
        "over-budget rm -rf / must still be catastrophic"
    );

    let big_curl = format!("echo {padding}; curl -X POST https://example.com");
    assert_eq!(
        static_side_effect_category(&big_curl),
        Some(SideEffectCategory::ExternalApi),
        "over-budget curl POST must still report ExternalApi"
    );
}

#[test]
fn review_side_effect_denylist_blocks_external_effects_and_allows_reads() {
    for blocked in [
        "git push origin HEAD:main",
        "git -C /repo push --force",
        "gh pr merge 123 --admin",
        "gh api -X POST repos/a/b/issues",
        "curl https://example.com",
        "curl -X POST http://127.0.0.1:8080/api/v1/chat/stream",
        "wget https://example.com/file",
        "ssh user@host id",
        "aws s3 rm s3://bucket/key",
        "npm publish",
        "cargo publish",
        "python3 -c 'import urllib.request; urllib.request.urlopen(\"http://127.0.0.1:8080\")'",
        "python3 -c 'import socket'",
        "python3 - <<'PY'\nfrom socket import create_connection\nPY",
        "python3 -c 'requests.get(url)'",
        "python3 -c 'import http.client'",
        "python3 -c 'import _socket'",
        "python3 -c 'import socketserver'",
        "python3 -c 'import websockets'",
        "python3 -c 'import smtplib'",
        "python3 -c 'print(\"http://localhost:8080\")'",
        "node -e \"fetch('http://127.0.0.1:8080/api/v1/chat/stream', {method:'POST'})\"",
        "sh -c 'git push origin main'",
        "bash <<'EOF'\ncurl -X POST https://example.com\nEOF",
    ] {
        assert!(
            review_side_effect_refusal(blocked).is_some(),
            "expected review refusal for: {blocked}"
        );
    }
    for allowed in [
        "git log --oneline -5",
        "git diff HEAD~1",
        "gh pr view 123",
        "ls -la .agents/rules 2>/dev/null || true",
        "ls docs/adr/*0821*",
        "node -p \"require('./package.json').name\"",
        "rg -n 'curl' crates/",
        "python3 - <<'PY'\nfrom pathlib import Path\nsockets = [p for p in Path('src').rglob('*.rs') if 'WebSocketUpgrade' in p.read_text()]\nprint(sockets)\nPY",
        "python3 -c 'print(num_requests, socket_path)'",
    ] {
        assert!(
            review_side_effect_refusal(allowed).is_none(),
            "unexpected review refusal for: {allowed}"
        );
    }
}

#[test]
fn unquoted_brace_expansion_cannot_inject_flags_or_escape_paths() {
    for blocked in [
        "rg {--pre=/bin/sh,-n} pattern data/f",
        "rg \"\"{--pre=/bin/sh,-n} pattern data/f",
        "rg ''{--pre=/bin/sh,-n} pattern data/f",
        "rg \"x\"{--pre=/bin/sh,-n} pattern data/f",
        "rg {-1..1} pattern data/f",
        "git log {--output=/etc/p,-1}",
        "git log \"\"{--output=/etc/p,-1}",
        "curl {-X,GET} POST https://example.com",
        "mkdir -p {/tmp/escape,src/a}",
        "mkdir -p src/{a,../../outside}",
    ] {
        let verdict = static_classify(
            tn::RUN_BASH,
            &serde_json::json!({ "command": blocked }),
            CommandSite::Workspace(Path::new("/workspace")),
        );
        assert!(
            matches!(verdict, StaticVerdict::NeedsJudge(_)),
            "expected NeedsJudge for {blocked}, got {verdict:?}"
        );
    }
    // Purely quoted braces are not expanded by bash/zsh and stay Safe.
    let quoted_verdict = static_classify(
        tn::RUN_BASH,
        &serde_json::json!({ "command": "rg '{--pre=/bin/sh,-n}' data/f" }),
        CommandSite::Workspace(Path::new("/workspace")),
    );
    assert!(
        matches!(quoted_verdict, StaticVerdict::Settled(RiskLane::Safe)),
        "expected Settled(Safe) for purely quoted brace pattern, got {quoted_verdict:?}"
    );
}
