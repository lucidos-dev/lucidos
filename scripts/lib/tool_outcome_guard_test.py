import unittest

from tool_outcome_guard import violations


class ToolOutcomeGuardTest(unittest.TestCase):
    def test_rejects_in_band_errors_and_ignored_status(self):
        source = '''
fn run() {
    Ok("Error: refused".into());
    Ok ( /* reason */
        format!(r#"HTTP Error {}"#, status));
    lift_legacy_string(text);
    let AgentEvent::ToolResult { status: _, .. } = event;
}
'''
        self.assertEqual([line for line, _ in violations(source)], [3, 4, 6, 7])

    def test_scans_production_after_ignoring_literals_comments_and_inline_tests(self):
        source = '''
// Ok("Error: refused".into());
/* nested /* comment */ Ok("Error: refusal"); */
const EXAMPLE: &str = r#"#[cfg(test)] Ok("Error: refused")"#;
#[cfg(test)]
mod tests {
    fn test() { Ok("Error: refused }".into()); }
}
fn result() { Ok("Error: failed".into()); }
'''
        self.assertEqual([line for line, _ in violations(source)], [9])

    def test_accepts_in_band_content_as_data_only_on_a_typed_branch(self):
        self.assertEqual(list(violations('''
Err("Error: failed".into());
ToolExecutionOutcome::success_data("Error: raw file text");
Ok(format!("Read {} bytes", len));
''')), [])


if __name__ == "__main__":
    unittest.main()
