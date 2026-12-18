use lucidos_core::engine::review_verdict::REVIEW_FINDINGS_SCHEMA_JSON;
use std::path::{Path, PathBuf};

/// INVARIANT: The Lucidos gate extension, the only code Lucidos loads into pi. Nothing
/// in the build parses it, so the pi contract suite and a Vitest case do.
pub const GATE_EXTENSION_SOURCE: &str = include_str!("pi_gate_extension.ts");

const GATE_EXTENSION_FILE: &str = "lucidos-gate.ts";

/// INVARIANT: The status key and command name the extension proves itself with. The
/// driver sends no prompt before it saw this key carry the spawn's nonce.
pub const PROOF_KEY: &str = "lucidos-gate";

pub const GATE_COMMAND_ENV: &str = "LUCIDOS_PI_GATE_COMMAND";

pub const GATE_NONCE_ENV: &str = "LUCIDOS_PI_GATE_NONCE";

const GATE_SUBCOMMAND: &str = "pi-gate";

/// INVARIANT: `dir` must be a folder the agent sandbox denies to agent writes. An agent
/// that could rewrite this file could switch its own gate off.
pub fn write_gate_extension(dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(GATE_EXTENSION_FILE);
    let source = GATE_EXTENSION_SOURCE.replace(
        r#"{ $id: "LUCIDOS_REVIEW_VERDICT_SCHEMA" }"#,
        REVIEW_FINDINGS_SCHEMA_JSON,
    );
    std::fs::write(&path, source)?;
    Ok(path)
}

pub fn gate_command_value(lucidos_cli: &Path) -> String {
    serde_json::json!([lucidos_cli.to_string_lossy(), GATE_SUBCOMMAND]).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_pi_tools::{
        PiTool, QUESTION_TOOL, READ_ONLY_REVIEW_ENV, SUBMIT_REVIEW_VERDICT_TOOL,
    };

    #[test]
    fn the_extension_reads_the_names_the_engine_sets() {
        for name in [GATE_COMMAND_ENV, GATE_NONCE_ENV, READ_ONLY_REVIEW_ENV] {
            assert!(
                GATE_EXTENSION_SOURCE.contains(&format!("process.env.{name}")),
                "the gate extension never reads {name}"
            );
        }
        for (constant, value) in [
            ("PROOF_KEY", PROOF_KEY),
            ("QUESTION_TOOL", QUESTION_TOOL),
            ("REVIEW_VERDICT_TOOL", SUBMIT_REVIEW_VERDICT_TOOL),
        ] {
            assert!(
                GATE_EXTENSION_SOURCE.contains(&format!("const {constant} = \"{value}\";")),
                "the gate extension's {constant} is not {value:?}"
            );
        }
    }

    #[test]
    fn the_extension_blocks_on_every_answer_but_an_explicit_allow() {
        assert!(GATE_EXTENSION_SOURCE.contains("if (verdict?.decision !== \"allow\") {"));
        assert!(GATE_EXTENSION_SOURCE.contains("if (!answer.ok) return { block: true"));
    }

    #[test]
    fn the_extension_is_written_into_the_folder_it_is_given() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("pi").join("thread-1");
        let path = write_gate_extension(&dir).unwrap();
        assert_eq!(path, dir.join(GATE_EXTENSION_FILE));
        let installed = std::fs::read_to_string(&path).unwrap();
        assert!(installed.contains(REVIEW_FINDINGS_SCHEMA_JSON));
        assert!(!installed.contains("REVIEW_VERDICT_SCHEMA"));
        std::fs::write(&path, "tampered").unwrap();
        write_gate_extension(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), installed);
    }

    #[test]
    fn the_gate_command_is_a_json_argv_naming_the_cli_subcommand() {
        let value = gate_command_value(Path::new("/opt/lucidos/bin/lucidos"));
        let argv: Vec<String> = serde_json::from_str(&value).unwrap();
        assert_eq!(argv, ["/opt/lucidos/bin/lucidos", GATE_SUBCOMMAND]);
        let cli = include_str!("../../lucidos-cli/src/main.rs");
        assert!(
            cli.contains(&format!(
                "#[command(name = \"{GATE_SUBCOMMAND}\", hide = true)]"
            )),
            "the CLI has no hidden `{GATE_SUBCOMMAND}` subcommand"
        );
    }

    #[test]
    fn the_pi_question_tool_is_a_question_tool_and_pi_work_tools_are_not() {
        use lucidos_engine::runtime::is_user_question_tool;

        for tool in PiTool::ALL {
            assert_eq!(
                is_user_question_tool(tool.pi_name()),
                tool == PiTool::AskUserQuestion,
                "{}",
                tool.pi_name()
            );
        }
    }
}
