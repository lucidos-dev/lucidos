"""Contract tests for repository-owned Software Factory evidence writers."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import factory_evidence as factory


REPO = '/example/repo'
BRANCH = 'agent/target'
HEAD = '1' * 40
FORK = '2' * 40
VERSION = 'a' * 64
FORK_VERSION = 'b' * 64
PROPOSAL = 'deed0000-1234-5678-9abc-000000000001'
PLAN = 'docs/plans/plan.md'
CONTEXT = (REPO, BRANCH, HEAD)


def option(label, scope=None, **binding):
    result = {'label': label}
    if scope is not None:
        result['approval'] = {'scope': scope, **binding}
    return result


class PlanCardTests(unittest.TestCase):
    def setUp(self):
        self.emit = self.enterContext(patch.object(factory, 'emit', return_value=PROPOSAL))
        self.cli = self.enterContext(patch.object(factory, 'cli', return_value='PROPOSED'))
        self.committed_plan = factory.policy.committed_plan
        self.lookup = self.enterContext(patch.object(factory.policy, 'committed_plan',
                                                     side_effect=[VERSION, FORK_VERSION]))

    def card(self, options, kind='implementation'):
        return factory.plan_card(CONTEXT, PLAN, kind, {'question': 'Approve?', 'options': options})

    def test_card_options_bind_scope_proposal_and_exact_version(self):
        opts = [option('Approve', 'implement'), option('Later', 'plan-only'),
                option('Fresh session', 'implement'), option('Narrow fork', 'implement', revision=FORK)]
        card = self.card(opts)
        self.assertEqual(self.cli.call_args_list[0].args, ('prepare-question', '--help'))
        name, proposal = self.emit.call_args.args
        self.assertEqual(name, 'SoftwareFactoryPlanProposed')
        self.assertEqual(proposal['variants'], [dict(plan_path=PLAN, plan_version=FORK_VERSION)])
        self.assertEqual(proposal['plan_version'], VERSION)
        self.assertEqual(len(card['options']), 4)
        for raw, scope, version in zip(card['options'], ['implement', 'plan-only', 'implement', 'implement'],
                                       [VERSION, VERSION, VERSION, FORK_VERSION]):
            self.assertNotIn('approval', raw)
            binding = raw['emits']
            self.assertEqual(binding['ref_event_id'], PROPOSAL)
            self.assertEqual(binding['event_type'], 'SoftwareFactoryPlanApproved')
            self.assertEqual(binding['digest'], version)
            self.assertEqual(binding['payload']['scope'], scope)
            self.assertEqual(binding['payload']['proposal_id'], PROPOSAL)
            self.assertEqual(binding['payload']['plan_version'], version)
            self.assertEqual(binding['payload']['branch_name'], BRANCH)
            self.assertEqual(binding['payload']['repo_root'], REPO)
            self.assertNotIn('actor', binding['payload'])

    def test_design_only_and_nonapproval_option(self):
        card = self.card([option('Approve design', 'plan-only'), option('Request changes')], 'design')
        self.assertEqual(self.emit.call_args.args[1]['plan_kind'], 'design')
        self.assertEqual(card['options'][1], {'label': 'Request changes'})
        self.assertEqual(card['options'][0]['emits']['payload']['scope'], 'plan-only')

    def test_design_cannot_request_implementation(self):
        with self.assertRaises(ValueError):
            self.card([option('Approve', 'implement'), 'Request changes'], 'design')
        self.emit.assert_not_called()

    def test_a_single_option_never_emits_proposal(self):
        with self.assertRaisesRegex(ValueError, 'Invalid card shape'):
            self.card([option('Approve', 'implement')])
        self.emit.assert_not_called()

    def test_inherited_marker_stays_inherited(self):
        self.cli.return_value = 'SATISFIED'
        with self.assertRaises(ValueError):
            self.card([option('Approve', 'implement')])
        self.emit.assert_not_called()

    def test_unavailable_card_transport_never_emits_proposal(self):
        self.cli.side_effect = subprocess.CalledProcessError(1, 'lucidos')
        with self.assertRaises(subprocess.CalledProcessError):
            self.card([option('Approve', 'implement')])
        self.emit.assert_not_called()

    def test_unverifiable_binding_never_emits_proposal(self):
        self.lookup.side_effect = [VERSION, None]
        with self.assertRaises(ValueError):
            self.card([option('Fork', 'implement', revision=FORK), 'Request changes'])
        self.emit.assert_not_called()

    def test_plan_blob_hash_matches_status_normalization_and_ignores_dirty_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            def git(*args):
                return subprocess.check_output(['git', '-C', tmp, *args], stderr=subprocess.DEVNULL).decode().strip()

            git('init', '--quiet')
            path = Path(tmp, 'plan.md')
            path.write_text('# Plan\n\n- **Status**: Proposed\n')
            git('add', 'plan.md')
            git('-c', 'user.name=Test', '-c', 'user.email=test@example.com', '-c', 'commit.gpgsign=false', 'commit', '-m', 'Add plan')
            sha = git('rev-parse', 'HEAD')
            path.write_text('Different dirty content\n')
            self.assertEqual(self.committed_plan(tmp, sha, 'plan.md'),
                             factory.policy.plan_version(b'# Plan\n\n- **Status**: Approved\n'))


class AcknowledgmentTests(unittest.TestCase):
    def test_emits_only_legacy_acknowledgments_with_exact_head_and_no_approval(self):
        for state, files in [('acknowledged_simple', None), ('bounded_security_fix', ['src/fix.rs'])]:
            with patch.object(factory.policy, 'load_evidence', return_value={'plan': {
                    'state': state, 'reason': 'A bounded test case', 'files': files}}), patch.object(factory, 'emit') as emit:
                factory.acknowledgment(CONTEXT)
                name, payload = emit.call_args.args
                self.assertEqual(name, 'SoftwareFactoryPlanProposed')
                self.assertEqual(payload['commit_sha'], HEAD)
                self.assertEqual(payload['kind'], state)
                self.assertEqual(payload.get('file_bound'), files)
                self.assertNotIn('actor', payload)
        with patch.object(factory.policy, 'load_evidence', return_value={'plan': {'state': 'planned'}}), patch.object(factory, 'emit') as emit:
            factory.acknowledgment(CONTEXT)
            emit.assert_not_called()


def cert(seq=2, name='HardeningPassed', sha=HEAD, tier='fast', actor=None, matches=True):
    return {'id': str(seq), 'event_type': name, 'sequence': seq, 'source_matches': matches,
            'actor': actor or {'kind': 'api', 'mode': 'agent'},
            'payload': {'commit_sha': sha, 'tier': tier}}


class ReviewedHeadsTests(unittest.TestCase):
    def result(self, rows, member=None, fork=None):
        scoped = {'branch': 'subject', 'snapshot': member, 'fork': fork}
        with patch.object(factory, 'query', return_value=[scoped]), \
                patch.object(factory.policy, 'load_evidence', return_value=rows) as lookup:
            heads = factory.reviewed_heads(CONTEXT)
            lookup.assert_called_once_with(REPO, 'subject')
            return heads

    def test_child_fast_pass_and_exact_lane_full_pass(self):
        self.assertEqual(self.result({'events': [cert()], 'applied': 0}), [HEAD])
        self.assertEqual(self.result({'events': [cert(tier='full')], 'applied': 0}, HEAD), [HEAD])
        self.assertEqual(self.result({'events': [cert()], 'applied': 0}, HEAD), [])
        self.assertEqual(self.result({'events': [cert(tier='full', sha=FORK)], 'applied': 0}, HEAD), [])

    def test_forked_child_covers_only_its_range(self):
        self.assertEqual(self.result({'events': [cert()], 'applied': 0}, fork=FORK), [f'{FORK}..{HEAD}'])
        self.assertEqual(self.result({'events': [cert()], 'applied': 0}, fork='not-a-sha'), [HEAD])

    def test_trusted_consumed_or_newer_wrong_sha_does_not_fall_back(self):
        legacy = {'head_sha': HEAD, 'tier': 'full'}
        self.assertEqual(self.result({'events': [cert(tier='full')], 'applied': 2, 'harden': legacy}, HEAD), [])
        self.assertEqual(self.result({'events': [cert(tier='full'), cert(seq=3, sha=FORK, tier='full')],
                                      'applied': 0, 'harden': legacy}, HEAD), [])

    def test_untrusted_evidence_does_not_hide_scoped_legacy(self):
        legacy = {'head_sha': HEAD, 'tier': 'full'}
        self.assertEqual(self.result({'events': [cert(matches=False)], 'applied': 0, 'harden': legacy}, HEAD), [HEAD])
        self.assertEqual(self.result({'events': [cert(name='HardeningCarried')], 'applied': 0, 'harden': legacy}, HEAD), [HEAD])
        self.assertEqual(self.result({'events': [cert(name='HardeningCarried', tier='full',
                         actor={'kind': 'event_hook', 'slug': 'software-factory-lane'})], 'applied': 0}, HEAD), [HEAD])


class HardeningEvidenceTests(unittest.TestCase):
    def test_only_exact_review_and_suite_passes_can_emit(self):
        with patch.object(factory, 'emit') as emit:
            factory.hardening_pass(CONTEXT, BRANCH, HEAD, 'fast', HEAD, ['ts', 'vitest'])
            name, payload = emit.call_args.args
            self.assertEqual(name, 'HardeningPassed')
            self.assertEqual(payload['commit_sha'], HEAD)
            self.assertEqual(payload['reviewed_head'], HEAD)
            self.assertEqual(payload['tier'], 'fast')
            self.assertEqual(json.loads(json.dumps(payload['suites'])), {'ts': 'pass', 'vitest': 'pass'})
            emit.reset_mock()
            with self.assertRaises(ValueError):
                factory.hardening_pass(CONTEXT, BRANCH, FORK, 'fast', HEAD, ['ts'])
            with self.assertRaises(ValueError):
                factory.hardening_pass(CONTEXT, BRANCH, HEAD, 'fast', FORK, ['ts'])
            with self.assertRaises(ValueError):
                factory.hardening_pass(CONTEXT, 'agent/other', HEAD, 'fast', HEAD, ['ts'])
            emit.assert_not_called()

    def test_emit_uses_positional_event_type_and_requires_agent_origin(self):
        with patch.dict('os.environ', {'LUCIDOS_AGENT_ORIGIN_TOKEN': 'tok', 'LUCIDOS_THREAD_ID': 'tid'}), \
                patch.object(factory, 'cli', return_value=json.dumps({'success': True, 'event_id': PROPOSAL})) as cli:
            event_id = factory.emit('HardeningPassed', {'summary': 'Passed fast hardening'})
            self.assertEqual(event_id, PROPOSAL)
            self.assertEqual(cli.call_args.args,
                             ('events', 'emit', 'HardeningPassed', '--payload', '{"summary": "Passed fast hardening"}'))
        with patch.dict('os.environ', {}, clear=True):
            with self.assertRaises(ValueError):
                factory.emit('HardeningPassed', {'summary': 'Passed fast hardening'})


if __name__ == '__main__':
    unittest.main()
