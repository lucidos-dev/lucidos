#!/usr/bin/env python3
"""Write repository evidence alongside the engine's legacy markers."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import uuid


# Read certificates with the same actor, consumption and fallback rules as the
# plugin. Import the policy code, never run its hook entry point.
reader = Path(__file__).resolve().parents[2] / 'plugins/software-factory-plan-rule/scripts/plan_rule.py'
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location('software_factory_policy', reader)
policy = importlib.util.module_from_spec(spec)
spec.loader.exec_module(policy)


# Match ADRs 0465 and 0829: direct integrated children and local snapshots
# from this specific batch. The certificate lookup still keys by repo/branch.
SCOPE_SQL = """
BEGIN READ ONLY;
SET LOCAL statement_timeout = '3s';
WITH parent AS (
    SELECT thread_id FROM public.events
    WHERE event_type = 'SessionStarted' AND payload->>'branch' = :'branch'
    ORDER BY sequence DESC LIMIT 1
), children AS (
    SELECT s.branch, NULL::text AS snapshot, NULLIF(t.coding_agent_fork_sha, '') AS fork
    FROM parent p JOIN public.thread_summaries t ON t.parent_thread_id = p.thread_id
    JOIN LATERAL (
        SELECT payload->>'branch' AS branch FROM public.events
        WHERE event_type = 'SessionStarted' AND thread_id = t.thread_id
        ORDER BY sequence DESC LIMIT 1
    ) s ON true
    WHERE t.coding_agent_integrated AND s.branch IS NOT NULL AND s.branch <> ''
), batch AS (
    SELECT payload->'data'->'members' AS members FROM public.events
    WHERE event_type = 'LaneBatchStarted' AND aggregate_id = :'batch'
    ORDER BY sequence DESC LIMIT 1
), members AS (
    SELECT c.branch_name AS branch, m->>'snapshot_sha' AS snapshot, NULL::text AS fork
    FROM batch b CROSS JOIN LATERAL jsonb_array_elements(b.members) m
    JOIN public.changes c ON c.id = (m->>'change_id')::uuid
    WHERE c.repo_root = :'repo' AND m->>'remote' IS NULL
      AND m->>'snapshot_sha' IS NOT NULL
)
SELECT COALESCE(jsonb_agg(to_jsonb(scoped)), '[]'::jsonb) FROM (
    SELECT * FROM children UNION SELECT * FROM members
) scoped;
COMMIT;
"""


# The legacy proposal is the `PlanProposed` written with the marker: its
# `created` is the marker's `planned_at` (`plan_lifecycle::propose`).
LEGACY_PROPOSAL_SQL = """
BEGIN READ ONLY;
SET LOCAL statement_timeout = '3s';
SELECT COALESCE((
    SELECT jsonb_build_object('kind', e.payload->>'kind', 'plan_sha', e.payload->>'plan_sha',
                              'plan_path', e.payload->>'plan_path',
                              'branch_name', e.payload->>'branch_name')
    FROM public.planned_branches p JOIN public.events e
      ON e.event_type = 'PlanProposed' AND e.created = p.planned_at
     AND e.payload->>'plan_path' = p.plan_path AND e.payload->>'branch_name' = p.branch_name
    WHERE p.repo_root = :'repo' AND p.branch_name = :'branch' AND p.state = 'proposed'
    ORDER BY e.sequence DESC LIMIT 1
), 'null'::jsonb);
COMMIT;
"""


def query(sql, **variables):
    env = {k: v for k, v in os.environ.items() if not k.startswith('PG') and k != 'LUCIDOS_DATABASE_URL'}
    env.update(policy.parse_pg_env(os.environ['LUCIDOS_DATABASE_URL']))
    args = ['psql', '-XqwAt', '-v', 'ON_ERROR_STOP=1']
    for name, value in variables.items():
        args.extend(['-v', f'{name}={value}'])
    result = subprocess.run([*args, '-f', '-'], env=env, input=sql, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=True, timeout=7)
    return json.loads(result.stdout)


def cli(*args):
    result = subprocess.run([os.environ.get('HS_LUCIDOS_CMD', 'lucidos'), *args], text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=True, timeout=10)
    return result.stdout.strip()


def context():
    def git(*args):
        return subprocess.check_output(['git', *args], text=True, stderr=subprocess.DEVNULL,
                                       timeout=5).removesuffix('\n')

    root = str(Path(git('rev-parse', '--path-format=absolute', '--git-common-dir')).resolve().parent)
    return root, git('symbolic-ref', '--quiet', '--short', 'HEAD'), git('rev-parse', '--verify', 'HEAD^{commit}')


def subject(ctx, summary):
    repo, branch, _ = ctx
    return dict(repo_root=repo, branch_name=branch, summary=summary)


def emit(name, payload):
    if not os.environ.get('LUCIDOS_AGENT_ORIGIN_TOKEN') or not os.environ.get('LUCIDOS_THREAD_ID'):
        raise ValueError('No agent origin')
    result = json.loads(cli('events', 'emit', name, '--payload', json.dumps(payload)))
    if result.get('success') is not True:
        raise ValueError('Evidence was not recorded')
    return str(uuid.UUID(result['event_id']))


def binding(path, sha):
    version = policy.committed_plan('.', sha, path)
    if not version:
        raise ValueError('No committed UTF-8 plan')
    return dict(plan_path=path, plan_version=version)


def require_legacy_proposal(ctx, path, kind):
    """Refuse a default binding other than the revision the legacy marker proposed."""
    repo, branch, sha = ctx
    legacy = query(LEGACY_PROPOSAL_SQL, repo=repo, branch=branch)
    expected = dict(kind=kind, plan_sha=policy.plan_blob('.', sha, path), plan_path=path, branch_name=branch)
    if not isinstance(legacy, dict) or not policy.is_oid(expected['plan_sha']) or legacy != expected:
        raise ValueError('Default binding is not the legacy proposal')


def plan_card(ctx, path, kind, card):
    cli('prepare-question', '--help')
    if cli('planned', 'state') != 'PROPOSED':
        raise ValueError('No new legacy proposal')

    question = card['question']
    options = card['options']
    if not isinstance(question, str) or not question.strip() or not isinstance(options, list) or not 2 <= len(options) <= 4:
        raise ValueError('Invalid card shape')
    default = binding(path, ctx[2])
    require_legacy_proposal(ctx, path, kind)
    choices, variants, labels = [], [], set()
    for raw in options:
        opt = {'label': raw} if isinstance(raw, str) else raw.copy()
        approval = opt.pop('approval', None)
        label = opt['label']
        if not isinstance(label, str) or not label.strip() or label in labels or 'emits' in opt:
            raise ValueError('Invalid or duplicate option')
        labels.add(label)
        selected = None
        scope = None
        if approval is not None:
            scope = approval['scope']
            if (scope not in ('plan-only', 'implement') or (kind == 'design' and scope != 'plan-only')
                    or opt.get('quiet') or approval.keys() - {'scope', 'revision'}):
                raise ValueError('Invalid approval scope or option')
            fork_sha = approval.get('revision', ctx[2])
            selected = default if fork_sha == ctx[2] else binding(path, fork_sha)
            if selected != default and selected not in variants:
                variants.append(selected)
        choices.append((opt, selected, scope))
    if not any(selected for _, selected, _ in choices):
        raise ValueError('Card has no approval choices')

    proposal = dict(subject(ctx, f'Proposed {kind} plan'), kind='proposed', plan_kind=kind, **default)
    if variants:
        proposal['variants'] = variants
    proposal_id = emit(policy.PLAN_PROPOSED, proposal)
    for opt, selected, scope in choices:
        if selected is not None:
            opt['emits'] = dict(event_type=policy.PLAN_APPROVED, ref_event_id=proposal_id,
                                digest=selected['plan_version'], payload=dict(
                                    subject(ctx, f'Selected {scope} plan approval'), proposal_id=proposal_id,
                                    scope=scope, **selected))
    return dict(question=question, options=[opt for opt, _, _ in choices], multi_select=False)


def acknowledgment(ctx):
    repo, branch, sha = ctx
    rows = policy.load_evidence(repo, branch)
    marker = rows['plan'] or {}
    kind, reason = marker.get('state'), marker.get('reason')
    if kind not in ('acknowledged_simple', 'bounded_security_fix'):
        return
    if not isinstance(reason, str) or not reason.strip():
        raise ValueError('Legacy acknowledgment lacks a reason')
    payload = dict(subject(ctx, 'Acknowledged change at the current snapshot'), kind=kind,
                   reason=reason, commit_sha=sha)
    if kind == 'bounded_security_fix':
        files = marker.get('files')
        if not (policy.string_list(files) and 0 < len(files) <= 10 and all(map(policy.relative_path, files))):
            raise ValueError('Legacy acknowledgment lacks a valid file bound')
        payload['file_bound'] = files
    emit(policy.PLAN_PROPOSED, payload)


def reviewed_heads(ctx):
    repo, branch, _ = ctx
    batch = ''
    if branch.startswith('lane/'):
        try:
            batch = str(uuid.UUID(branch.removeprefix('lane/')))
        except ValueError:
            pass
    subjects = query(SCOPE_SQL, repo=repo, branch=branch, batch=batch)
    heads = set()
    certs = {}
    for item in subjects:
        source, snapshot = item['branch'], item['snapshot']
        if source not in certs:
            rows = policy.load_evidence(repo, source)
            certs[source] = policy.certificate(rows, rows['events'])
        sha, tier, _ = certs[source]
        if not policy.is_oid(sha) or tier not in ('fast', 'full'):
            continue
        fork = item.get('fork')
        if snapshot is None and policy.is_oid(fork):
            heads.add(f'{fork}..{sha}')
        elif snapshot is None or (tier == 'full' and sha == snapshot):
            heads.add(sha)
    return sorted(heads)


def review_coverage(sha):
    command = os.environ.get('HS_COVERAGE_CMD')
    if command:
        raw = subprocess.check_output([command], text=True, stderr=subprocess.DEVNULL, timeout=10)
    else:
        raw = cli('hardened', 'coverage')
    answer = json.loads(raw)
    base = answer['covered_head']
    expected = 'covered' if base == sha else 'uncovered'
    if answer['head_sha'] != sha or answer['state'] != expected or not policy.is_oid(base):
        raise ValueError('No verified review base')
    if not isinstance(answer['links'], list):
        raise ValueError('Invalid review links')
    ids = [str(uuid.UUID(link['event_id'])) for link in answer['links'] if link['rule'] == 'verdict']
    return base, ids


def hardening_pass(ctx, branch, sha, tier, reviewed, suites, review_event_ids=()):
    if branch != ctx[1] or sha != ctx[2] or reviewed != sha or tier not in ('fast', 'full'):
        raise ValueError('Evidence is not for the current reviewed commit')
    emit(policy.HARDENING_PASSED, dict(subject(ctx, f'Passed {tier} hardening'),
                                     commit_sha=sha, tier=tier, reviewed_head=reviewed,
                                     review_event_ids=list(review_event_ids), suites=dict.fromkeys(suites, 'pass')))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    card = commands.add_parser('plan-card', help='emit a proposal and print option-bound question JSON')
    card.add_argument('path')
    card.add_argument('--kind', choices=('design', 'implementation'), default='implementation')
    commands.add_parser('acknowledgment', help='report the legacy acknowledgment at the current snapshot')
    commands.add_parser('reviewed-heads', help='list scoped and unconsumed certified heads')
    commands.add_parser('review-base', help='print the newest covered first parent or HEAD')
    hardening = commands.add_parser('hardening-pass', help='internal: report the suite runner’s verified pass')
    hardening.add_argument('branch')
    hardening.add_argument('sha')
    hardening.add_argument('tier', choices=('fast', 'full'))
    hardening.add_argument('suites', nargs='*')
    args = parser.parse_args()
    try:
        if args.command == 'hardening-pass':
            reviewed, ids = review_coverage(args.sha)
            # Re-read the branch and HEAD after the engine query, just before emit.
            hardening_pass(context(), args.branch, args.sha, args.tier, reviewed, args.suites, ids)
            return 0
        ctx = context()
        if args.command == 'plan-card':
            print(json.dumps(plan_card(ctx, args.path, args.kind, json.load(sys.stdin))))
        elif args.command == 'acknowledgment':
            acknowledgment(ctx)
        elif args.command == 'reviewed-heads':
            for head in reviewed_heads(ctx):
                print(head)
        elif args.command == 'review-base':
            base, ids = review_coverage(ctx[2])
            if ids:
                rounds = Path('.lucidos/harden-rounds')
                checker = Path(__file__).resolve().parents[1] / 'review-rounds.sh'
                subprocess.run([checker, 'check-triage', '--spawns', rounds / 'spawns',
                                '--since-file', rounds / 'since', '--completed', '.lucidos/harden-triage',
                                '--head', ctx[2], '--event-ids', *ids],
                               check=True, timeout=30)
            print(base)
    except (policy.SourceFailure, KeyError, TypeError, ValueError, AttributeError, OSError,
            subprocess.SubprocessError):
        # Never print subprocess exceptions: they can contain inputs or URLs.
        if args.command == 'hardening-pass':
            print('No domain certificate: check exact review coverage, current commit and event recording.', file=sys.stderr)
        else:
            print(f'Software Factory {args.command}: evidence unavailable; legacy gates remain active.', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
