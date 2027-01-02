#!/usr/bin/env bash
# Hermetic reference fixtures: scratch repositories, no services or signals.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
python3 - "$SCRIPT_DIR/../check-knowhow-refs.sh" <<'PY'
import json
import os
import re
import pathlib
import subprocess
import sys
import tempfile
import unittest

CHECK = pathlib.Path(sys.argv.pop()).resolve()
SCRATCH = CHECK.parents[1] / '.lucidos'
SCRATCH.mkdir(exist_ok=True)


class References(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(dir=SCRATCH)
        self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name)
        subprocess.run(['git', 'init', '-q', str(self.root)], check=True)
        self.put('mkdocs.yml', 'docs_dir: docs/site\n')
        self.put('docs/site/index.md', '# Site\n')
        for i in range(20):
            self.put(f'system-knowhow/doc-{i}.md', '# Reference\n')
        self.put('system-knowhow/workspace-audit.md', '| **high** | Meaning |\n')
        self.put('system-knowhow/workspace-learning.md', '# Learning\n')
        self.put('system-knowhow/workspace-audit/apps.md', '# Apps\n')
        self.put('system-knowhow/thread-events.md',
                 '| Event | When it fires | Volume | Persisted | Triggerable |\n'
                 '|---|---|---|---|---|\n'
                 '| `MessageReceived` | A message arrived. | per-action | yes | yes |\n')
        self.put('system-knowhow/lucidos-cli.md', '### `lucidos sample`\nCurrent command.\n')
        self.put('system-knowhow/js-sdk.md', '## lucidos.events: Event store\nRead events.\n')
        self.put('crates/demo/src/lib.rs', 'pub fn current() {}\n')
        self.settings = 'crates/lucidos-app/src/components/search/searchIndex.ts'
        self.put(self.settings, "const INDEX = [{ label: 'Models', path: 'Settings' }];")
        self.manifest = 'docs/generated/agent-surface.json'
        self.put(self.manifest, json.dumps({
            'schema_version': 1,
            'cli': {'name': 'lucidos', 'hidden': False, 'aliases': [], 'flags': ['help'],
                    'commands': [{'name': 'sample', 'aliases': [], 'hidden': False,
                                  'commands': [], 'flags': ['current']}]},
            'tools': {'offered': ['current_tool'], 'aliases': {'old_tool': 'current_tool'},
                      'retired': ['retired_tool']},
            'events': {'thread': ['MessageReceived'], 'system': ['AppCreated'], 'legacy': ['OldCreated']},
            'sdk_exports': ['events'],
        }))

    def put(self, name, body):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body)
        subprocess.run(['git', '-C', str(self.root), 'add', name], check=True)

    def check(self, body, expected):
        self.put('system-knowhow/doc-0.md', body)
        result = subprocess.run(['bash', str(CHECK)], cwd=self.root, capture_output=True, text=True)
        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        return result.stdout + result.stderr

    def test_cli(self):
        self.check('`lucidos sample --current`', 0)
        self.check('`lucidos sample --missing`', 1)
        self.check('`lucidos sample <value> --missing`', 1)
        self.check('`lucidos missing`', 1)
        self.check('```bash\nlucidos sample --missing\n```', 1)
        self.check('lucidos sample ' + chr(92) + '\n --missing', 1)
        self.check('`lucidos sample -- <command> --missing`', 0)

    def test_a_bare_flags_value_is_not_a_subcommand(self):
        surface = json.loads((self.root / self.manifest).read_text())
        surface['cli']['commands'][0]['commands'] = [
            {'name': 'sub', 'hidden': False, 'aliases': [], 'flags': [], 'commands': []}]
        self.put(self.manifest, json.dumps(surface))
        self.put('system-knowhow/lucidos-cli.md',
                 '### `lucidos sample`\nSample.\n### `lucidos sample sub`\nSub.\n')
        self.check('`lucidos sample --current value`', 0)
        self.check('`lucidos sample --current sub`', 0)
        self.check('`lucidos sample --current=value missing`', 1)
        self.check('`lucidos sample --current value missing`', 1)

    def test_reverse_event_coverage_requires_a_table_row(self):
        self.check('# Reference', 0)
        for body in ('# Events\n', '`MessageReceived` is mentioned.\n',
                     '```md\n| `MessageReceived` | Example | per-action |\n```\n',
                     '    | `MessageReceived` | Example | per-action |\n',
                     '<!--\n| `MessageReceived` | Hidden | per-action |\n-->\n'):
            self.put('system-knowhow/thread-events.md', body)
            self.assertIn('MessageReceived', self.check('# Reference', 1))

    def test_reverse_cli_coverage_requires_a_section(self):
        for body in ('# CLI\n', '`lucidos sample` in prose.\n',
                     '```md\n### `lucidos sample`\n```\n',
                     '<!-- ### `lucidos sample` -->\n',
                     '<!--\n### `lucidos sample`\n',
                     '```\n```md\n### `lucidos sample`\n```\n'):
            self.put('system-knowhow/lucidos-cli.md', body)
            self.assertIn('lucidos sample', self.check('# Reference', 1))

    def test_reverse_cli_grouped_headings_and_visibility(self):
        surface = json.loads((self.root / self.manifest).read_text())
        surface['cli']['commands'].extend([
            {'name': 'help', 'hidden': False, 'aliases': [], 'flags': [], 'commands': []},
            {'name': 'group', 'hidden': False, 'aliases': [], 'flags': [], 'commands': [
                {'name': name, 'hidden': False, 'aliases': [], 'flags': [], 'commands': []}
                for name in ('one', 'two', 'help')]},
            {'name': 'internal', 'hidden': True, 'aliases': [], 'flags': [], 'commands': [
                {'name': 'nested', 'hidden': False, 'aliases': [], 'flags': [], 'commands': []}]},
        ])
        self.put(self.manifest, json.dumps(surface))
        self.put('system-knowhow/lucidos-cli.md',
                 '### `lucidos sample`\nSample.\n'
                 '### `lucidos group one [--value A|B] | two`\nBoth commands.\n'
                 '### `lucidos help`\nHelp at every level.\n')
        self.check('# Reference', 0)
        self.put('system-knowhow/lucidos-cli.md',
                 '### `lucidos sample`\nSample.\n'
                 '### `lucidos group one` before you `two`\nOne command.\n'
                 '### `lucidos help`\nHelp.\n')
        self.assertIn('lucidos group two', self.check('# Reference', 1))
        self.put('system-knowhow/lucidos-cli.md',
                 '### `lucidos sample`\nSample.\n'
                 '### `lucidos group one` / `two`\nBoth commands.\n'
                 '### `lucidos help`\nHelp.\n')
        self.check('# Reference', 0)
        self.put('system-knowhow/lucidos-cli.md', '### `lucidos sample`\nSample.\n'
                 '### `lucidos group one`\nOne command.\n### `lucidos help`\nHelp.\n')
        self.assertIn('lucidos group two', self.check('# Reference', 1))

    def test_reverse_sdk_coverage_requires_namespace_heading(self):
        for body in ('# SDK\n', '`lucidos.events` in prose.\n',
                     '### lucidos.events\nNested heading.\n',
                     '```md\n## lucidos.events\n```\n',
                     '## lucidos.eventsExtra\nAnother namespace.\n'):
            self.put('system-knowhow/js-sdk.md', body)
            self.assertIn('lucidos.events', self.check('# Reference', 1))

    def test_reverse_missing_and_empty_docs(self):
        for name in ('thread-events', 'lucidos-cli', 'js-sdk'):
            path = self.root / ('system-knowhow/' + name + '.md')
            original = path.read_text()
            for body in (None, ''):
                if body is None:
                    path.unlink()
                else:
                    path.write_text(body)
                self.check('# Reference', 1)
            path.write_text(original)

    def test_tools(self):
        self.check('Use the `current_tool` tool.', 0)
        self.check('Use the `missing_tool` tool.', 1)
        self.check('Use the `missing_tool(value=1)` tool.', 1)
        self.check('Use the `old_tool(value=1)` tool.', 1)
        self.check('Use the `old_tool` tool.', 1)
        self.check('The `old_tool` tool is a legacy alias.', 0)
        self.check('The `retired_tool` tool is retired.', 0)
        self.check('Use the `retired_tool` tool.', 1)

    def test_qualifiers_apply_to_the_reference_not_the_whole_line(self):
        self.check('Use `lucidos sample --missing` to list invalid records.', 1)
        self.check('Use the `missing_tool` tool with no arguments.', 1)
        self.check('This is not a list of events: use `MissingCreated`.', 1)
        self.check('Removed `lucidos sample --missing`.', 0)
        self.check('There is no `missing_tool` tool.', 0)
        self.check('Call `missing_tool(value=1)`.', 1)

    def test_audit_event_names_keep_the_original_strict_check(self):
        for body in ('`MessageRecieved`', 'Retired event renames: `ContextAssembled` → `AppCreated`'):
            self.put('system-knowhow/workspace-audit/apps.md', body)
            self.check('# Reference', 1)
        self.put('system-knowhow/workspace-audit/apps.md', '# Reference')

    def test_events_and_scoped_domain_examples(self):
        self.check('`MessageReceived`, `AppCreated`', 0)
        self.check('`OldCreated`', 1)
        self.check('Legacy alias: `OldCreated`.', 0)
        self.check('on_event: OldCreated', 1)
        self.check('`MissingCreated`', 1)
        self.check('The event `InventedName`.', 1)
        self.check('on_event: InventedName', 1)
        self.check('There is no `InventedName` event.', 0)
        self.check('<!-- domain-event: SampleCreated: Example emitted by this recipe. -->\n`SampleCreated`', 0)
        self.put('system-knowhow/doc-1.md', '`SampleCreated`')
        self.check('<!-- domain-event: SampleCreated: Example emitted by this recipe. -->', 1)
        self.put('system-knowhow/doc-1.md', '# Reference')
        self.check('<!-- domain-event: SampleCreated: -->\n`SampleCreated`', 1)

    def test_symbols(self):
        self.check('`crates/demo/src/lib.rs::current`', 0)
        self.check('`crates/demo/src/lib.rs::missing`', 1)
        self.check('`crates/demo/src/missing.rs::current`', 1)
        self.check('`crates/demo/src/lib.rs::current()`', 0)
        self.check('`crates/demo/src/lib.rs::missing()`', 1)

    def test_cli_event_alias_requires_a_qualifier(self):
        surface = json.loads((self.root / self.manifest).read_text())
        surface['cli']['commands'].append({
            'name': 'events', 'aliases': [], 'hidden': False, 'flags': [],
            'commands': [{'name': 'emit', 'aliases': [], 'hidden': False, 'flags': [], 'commands': []}],
        })
        self.put(self.manifest, json.dumps(surface))
        self.put('system-knowhow/lucidos-cli.md', '### `lucidos sample`\nSample.\n'
                 '### `lucidos events emit`\nEmit a domain event.\n')
        self.check('`lucidos events emit OldCreated`', 1)
        self.check('Legacy example: `lucidos events emit OldCreated`.', 0)
        self.check('`lucidos events emit InventedName`', 1)

    def test_settings(self):
        self.check('Open **Settings → Models**.', 0)
        self.check('Open **Settings → Missing**.', 1)
        self.check('Settings →\nModels shows the registry.', 0)
        self.check('System Settings → Notifications.', 0)
        self.check('System Settings > Notifications.', 0)
        for separator in ('>', '->', '›'):
            self.assertIn('use Settings →', self.check(f'Open Settings {separator} Models.', 1))
            self.assertIn('use Settings →', self.check(f'Open Settings → Models {separator} Missing.', 1))
        self.assertIn('use Settings →', self.check('Open Settings > **Models**.', 1))
        self.assertIn('use Settings →', self.check('Open Settings >\nModels.', 1))
        self.assertIn('use Settings →', self.check('Open Settings> Models.', 1))
        self.assertIn('use Settings →', self.check('Open Settings>Models.', 1))
        self.assertIn('use Settings →', self.check('Open Settings → Models\n> Missing.', 1))
        self.assertIn('use Settings →', self.check('Open Settings → Providers → OpenAI (direct) > API key.', 1))
        self.check('Open Settings → Models\n\n> Quote.', 0)

    def test_provider_breadcrumb_resolves_imported_path(self):
        self.put(self.settings, "import { PROVIDERS_SETTINGS_PATH } from '../../store/modelProviders';\n"
                 "import { SYSTEM_ONE_PROVIDERS } from '../settings/judgmentBackend';\n"
                 "const INDEX = [{ label: 'GitHub Copilot', path: PROVIDERS_SETTINGS_PATH }, "
                 "{ label: 'OpenAI (direct)', path: PROVIDERS_SETTINGS_PATH }, "
                 "{ label: 'Region', path: `${PROVIDERS_SETTINGS_PATH} → Vertex AI` }, "
                 "...Object.values(SYSTEM_ONE_PROVIDERS).map((p) => ({ label: p.label, path: PROVIDERS_SETTINGS_PATH }))];")
        self.put('crates/lucidos-app/src/store/modelProviders.ts',
                 "export const PROVIDERS_SETTINGS_PATH = 'Settings → Providers';\n")
        self.put('crates/lucidos-app/src/components/settings/judgmentBackend.ts',
                 "export const SYSTEM_ONE_PROVIDERS = {\n"
                 "  typesafe: { id: 'typesafe', label: 'TypeSafe (Jev)' },\n"
                 "};\n")
        self.check('Open **Settings → Providers → GitHub Copilot**.', 0)
        self.check('Open **Settings → Providers → OpenAI (direct)** (Settings → Providers → OpenAI (direct)).', 0)
        self.check('Open **Settings → Providers → Vertex AI → Region**.', 0)
        self.check('Open **Settings → Providers → TypeSafe (Jev)**.', 0)
        self.check('Open **Settings → Providers → Github Copilot**.', 1)
        self.check('Open **Settings → Providers → OpenAI (wrong)**.', 1)
        self.check('Open **Settings → Providers → Vertex AI → Wrong**.', 1)

    def test_static_source_settings_paths(self):
        self.put(self.settings, "const INDEX = [{ label: 'Models', path: 'Settings' }, "
                 "{ label: 'Appearance & Behavior', path: 'Settings' }, "
                 "{ label: \"What's New\", path: 'Settings → System' }];")
        self.put('crates/demo/src/lib.rs',
                 'fn esc(s: &str) -> String { s.replace(\'"\', "&quot;") }\n'
                 'const HINT: &str = "Open Settings → ' + '\\' + '\n'
                 '    Models and pick a row (or open Settings → System → What\'s New).";\n'
                 'const RAW: &str = r#"[Settings → Models](settings:models)"#;\n'
                 'fn hint(page: &str) -> String { format!("Settings → {page}") }\n'
                 'const MAC: &str = "Open System Settings → Notifications.";\n'
                 '// "Settings → Missing"\n'
                 '/* "Settings → Missing" */\n')
        self.put('crates/demo/src/help.tsx',
                 "const style = 'Open Settings → Models'; // 'Settings → Missing'\n"
                 'const link = <p>Settings → Appearance &amp; Behavior</p>;\n'
                 'const styled = <p>Open Settings → <strong class="label">Models</strong>.</p>;\n'
                 'const nested = <p>Open Settings → <strong title={format({ labels: { name } })}>Models</strong>.</p>;\n'
                 'const btn = <p>Open Settings → <button>Models</button>.</p>;\n'
                 'const adjacent = <div><p>Settings → Models</p>\n<p>Choose a model.</p></div>;\n'
                 "const prose = <p>It's in Settings → System → What's New.</p>;\n"
                 "const later = <p>Open Settings → System → What's New; it's updated.</p>;\n"
                 'const dynamic = <p>Open Settings → {page}</p>;\n')
        self.put('crates/demo/src/escaped.ts', r"const hint = 'Open Settings → System → What\'s New';")
        self.put('crates/demo/src/help.test.ts', 'const fixture = "Settings → Not a real page";')
        self.check('# Reference', 0)
        self.put('crates/demo/src/typo.rs',
                 'fn esc(s: &str) -> String { s.replace(\'"\', "&quot;") }\n'
                 'const HINT: &str = "Settings → ' + '\\' + '\n    models";')
        self.put('crates/demo/src/typo.ts', 'const hint = `Settings → Models → Missing`;')
        self.put('crates/demo/src/typo.tsx',
                 'const bad = <p>Open Settings → <strong class="label">Missing</strong>.</p>;\n'
                 'const mid = <p>Settings → <strong>System</strong> → Backups</p>;\n')
        output = self.check('# Reference', 1)
        self.assertIn('crates/demo/src/typo.rs:2: Settings chain does not resolve: Settings → models', output)
        self.assertIn('crates/demo/src/typo.ts:1: Settings chain does not resolve: Settings → Models → Missing', output)
        self.assertIn('crates/demo/src/typo.tsx:1: Settings chain does not resolve: Settings → Missing', output)
        self.assertIn('crates/demo/src/typo.tsx:2: Settings chain does not resolve: Settings → System → Backups', output)

    def git(self, *args):
        subprocess.run(['git', '-c', 'user.name=Test', '-c', 'user.email=test@example.com',
                        *args], cwd=self.root, check=True)

    def test_new_source_separator_without_head(self):
        self.put('crates/demo/src/help.ts', "const hint = 'Settings > Models';\n")
        self.assertIn('crates/demo/src/help.ts:1: use Settings →', self.check('# Reference', 1))

    def test_new_source_separator_ignores_code_and_third_party_settings(self):
        self.put('crates/demo/src/lib.rs', 'fn q(s: &str) -> String { s.replace(\'"\', "&quot;") }\n'
                 'let settings: Option<Settings> = None;\n'
                 'impl From<&Settings> for Config {}\n'
                 'const HINT: &str = "See ChatGPT Settings > Usage.";\n')
        self.put('crates/demo/src/types.ts', 'type Mapping = Map<string, Settings> & Record<string, unknown>;\n')
        self.put('crates/demo/src/help.tsx',
                 'type HasSettings<T> = Map<string, Settings> extends T ? true : false;\n'
                 'const page = <Settings> Choose a row </Settings>;\n')
        self.check('# Reference', 0)
        self.put('crates/demo/src/help.ts',
                 "const hint = 'Open System Settings > Notifications or Settings → Models > Missing.';\n")
        self.assertIn('crates/demo/src/help.ts:1: use Settings →', self.check('# Reference', 1))
        self.put('crates/demo/src/help.ts', "const hint = 'Open Settings → Models.';\n")
        self.put('crates/demo/src/help.tsx', 'const page = <p>Open Settings > **Models**.</p>;\n')
        self.assertIn('crates/demo/src/help.tsx:1: use Settings →', self.check('# Reference', 1))
        self.put('crates/demo/src/help.tsx', 'const page = <p>Open Settings &gt; System &gt; Memory.</p>;\n')
        self.assertIn('crates/demo/src/help.tsx:1: use Settings →', self.check('# Reference', 1))
        self.put('crates/demo/src/help.tsx', 'const page = <p>Open Settings → Models.</p>;\n')
        self.put('crates/demo/src/lib.rs', 'const HINT: &str = "Open Settings> Models.";\n')
        self.assertIn('crates/demo/src/lib.rs:1: use Settings →', self.check('# Reference', 1))
        self.put('crates/demo/src/lib.rs', 'const HINT: &str = "Open Settings ' + '\\' + '\n    > Models.";\n')
        self.assertIn('crates/demo/src/lib.rs:1: use Settings →', self.check('# Reference', 1))

    def test_new_source_separator_without_main(self):
        self.git('branch', '-m', 'feature')
        self.put('crates/demo/src/help.ts', "const legacy = 'Settings > Models';\n")
        self.git('commit', '-qm', 'fixture')
        self.check('# Reference', 0)
        (self.root / 'crates/demo/src/help.ts').write_text(
            "const legacy = 'Settings > Models';\nconst added = 'Settings -> Models';\n")
        self.assertIn('crates/demo/src/help.ts:2: use Settings →', self.check('# Reference', 1))

    def test_new_source_separator_since_merge_base(self):
        self.put('crates/demo/src/help.ts', "const legacy = 'Settings > Models';\n")
        self.git('commit', '-qm', 'fixture')
        self.git('branch', '-M', 'main')
        self.git('checkout', '-qb', 'feature')
        self.put('crates/demo/src/help.ts',
                 "const legacy = 'Settings > Models';\nconst added = 'Settings -> Models';\n")
        self.git('commit', '-qm', 'new separator')
        self.git('config', 'diff.mnemonicPrefix', 'true')
        output = self.check('# Reference', 1)
        self.assertIn('crates/demo/src/help.ts:2: use Settings →', output)
        self.assertNotIn('crates/demo/src/help.ts:1:', output)

    def test_links(self):
        self.check('[reference](doc-1.md)', 0)
        self.check('[reference](missing.md)', 1)
        self.check('`![example](artifacts/sample.png)`', 0)
        self.check('```md\n![example](artifacts/sample.png)\n```', 0)
        self.check('[web](https://example.com) [anchor](#section)', 0)

    def test_section_references_name_the_file_that_holds_the_section(self):
        self.put('system-knowhow/split.md', '# Split\n## Parts\n')
        self.put('system-knowhow/split/part-a.md',
                 '## Alpha: the first\n### `lucidos sample run <x>`\n**Lead-in.** Text.\n'
                 '## \u00a73: Numbered\n## Beta (continued)\n')
        self.put('system-knowhow/split/part-b.md', '## Beta\n## 5. Plain number\n')
        part_a, part_b = 'system-knowhow/split/part-a.md', 'system-knowhow/split/part-b.md'
        self.check(f'See `{part_a}` \u00a7 Alpha: the first.', 0)
        self.check(f'See `{part_a}` \u00a7 `lucidos sample run`.', 0)
        self.check(f'See `{part_a}` \u00a7 Lead-in.', 0)
        self.check(f'See `{part_a}` \u00a73 and `{part_b}` \u00a7 Beta.', 0)
        self.check(f'See `{part_b}` \u00a7 5.', 0)
        self.check(f'See `{part_a}` \u00a7 Beta.', 1)
        self.check('See `system-knowhow/split.md` \u00a7 Alpha.', 1)
        self.check(f'See `{part_a}` \u00a7 Gamma.', 1)
        self.check(f'See `{part_a}` \u00a77.', 1)
        self.check('See `system-knowhow/gone.md` \u00a7 Alpha.', 1)
        self.put('docs/plans/note.md', 'See `system-knowhow/split.md` \u00a7 Alpha.')
        self.check(f'See `{part_a}` \u00a7 Alpha.', 0)
        self.put('system-knowhow/split/part-c.md', '## \u00a73.5: Sub\n')
        self.check(f'See `{part_a}` \u00a73.5.', 1)
        self.check(f'See `{part_a}` \u00a73.4.', 0)
        self.check(f'See `{part_a}` \u00a7 Alpha, \u00a7 Gamma.', 1)
        self.check(f'See `{part_a}` \u00a7 Alpha, \u00a7 Lead-in.', 0)
        self.check(f'See `{part_a}` \u00a7\u00a73, 7.', 1)
        self.check(f'See `{part_a}` \u00a7 Alpha for the permission request on this machine, and \u00a7 Gamma below.', 0)
        self.put('docs/caf\u00e9.md', f'See `{part_a}` \u00a7 Gamma.')
        self.check(f'See `{part_a}` \u00a7 Alpha.', 1)

    def test_site_includes_resolve_relative_paths_and_marker_ranges(self):
        page = 'docs/site/nested/page.markdown'
        target = '../../../system-knowhow/part.md'
        source = 'system-knowhow/part.md'
        self.put(source, '<!--start-->\nGlossary text.\n<!--end-->\n')
        self.put(page, f'{{% include-markdown "{target}" %}}')
        self.check('# Reference', 0)
        self.put(page, f'{{% include-markdown {target} %}}')
        self.assertIn('quoted source', self.check('# Reference', 1))
        self.put(page, f'{{%\n include-markdown "{target}"\n start="<!--start-->"\n end="<!--end-->"\n%}}')
        self.check('# Reference', 0)
        for content, diagnostic in (
            ('<!--end-->\nText.\n<!--start-->', 'end'),
            ('<!--start-->\nText.', 'end'),
            ('Text.\n<!--end-->', 'start'),
        ):
            with self.subTest(content=content):
                self.put(source, content)
                output = self.check('# Reference', 1)
                self.assertIn(f'{page}:1:', output)
                self.assertIn(f'<!--{diagnostic}-->', output)
        self.put(source, '<!--start-->\n<!--end-->')
        self.assertIn('empty range', self.check('# Reference', 1))
        (self.root / source).unlink()
        self.assertIn(target, self.check('# Reference', 1))

    def test_site_includes_follow_mkdocs_docs_dir_and_check_plain_includes(self):
        self.put('mkdocs.yml', 'docs_dir: "docs/moved site" # source pages\n')
        self.assertIn('docs/moved site', self.check('# Reference', 1))
        self.put('docs/moved site/index.md', '{% include "diagram.svg" %}')
        self.assertIn('diagram.svg', self.check('# Reference', 1))
        self.put('docs/moved site/diagram.svg', '<svg/>')
        self.check('# Reference', 0)

    def test_missing_or_empty_inputs(self):
        for name in (self.manifest, self.settings, 'crates/demo/src/lib.rs'):
            path = self.root / name
            original = path.read_text()
            for body in (None, ''):
                if body is None:
                    path.unlink()
                else:
                    path.write_text(body)
                self.check('`crates/demo/src/lib.rs::current`', 1)
            path.write_text(original)

    def test_empty_or_malformed_surface_arms(self):
        path = self.root / self.manifest
        original = json.loads(path.read_text())
        for key in ('cli', 'tools', 'events', 'sdk_exports'):
            broken = dict(original)
            broken[key] = {}
            path.write_text(json.dumps(broken))
            self.check('# Reference', 1)

    def test_harden_runs_lint_for_a_knowhow_only_diff_and_propagates_failure(self):
        source = (CHECK.parent / 'harden-gates.sh').read_text()
        for script in set(re.findall(r'\./(scripts/[A-Za-z0-9_/-]+\.sh)', source)):
            self.put(script, '#!/bin/bash\ntrue\n')
            (self.root / script).chmod(0o755)
        self.put('scripts/harden-gates.sh', source)
        (self.root / 'scripts/harden-gates.sh').chmod(0o755)
        for checker in ('check-knowhow-refs', 'check-retired-terms', 'check-audit-scans'):
            self.put(f'scripts/{checker}.sh', f'#!/bin/bash\ntouch {checker}-ran\n')
        self.put('bin/node', '#!/bin/bash\ntrue\n')
        (self.root / 'bin/node').chmod(0o755)
        subprocess.run(['git', 'add', '-A'], cwd=self.root, check=True)
        subprocess.run(['git', '-c', 'user.name=Test', '-c', 'user.email=test@example.com',
                        'commit', '-qm', 'fixture'], cwd=self.root, check=True)
        subprocess.run(['git', 'branch', '-M', 'main'], cwd=self.root, check=True)
        self.put('system-knowhow/doc-0.md', '# Changed knowhow')
        changed = subprocess.check_output(['git', 'diff', 'HEAD', '--name-only'], cwd=self.root, text=True)
        self.assertEqual(changed.strip(), 'system-knowhow/doc-0.md')
        env = dict(os.environ, PATH=str(self.root / 'bin') + os.pathsep + os.environ['PATH'])
        result = subprocess.run(['bash', 'scripts/harden-gates.sh'], cwd=self.root,
                                env=env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for checker in ('check-knowhow-refs', 'check-retired-terms', 'check-audit-scans'):
            self.assertTrue((self.root / f'{checker}-ran').is_file())
        self.put('scripts/check-knowhow-refs.sh', '#!/bin/bash\nfalse\n')
        result = subprocess.run(['bash', 'scripts/harden-gates.sh'], cwd=self.root,
                                env=env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)


unittest.main()
PY
