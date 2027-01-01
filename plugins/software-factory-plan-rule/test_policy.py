import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from scripts.plan_rule import (
    INVALID_PLAN,
    LANE_HOOK,
    committed_plan,
    evaluate,
    load_evidence,
    parse_pg_env,
    plan_version,
)

ROOT = "/example/repo"
BRANCH = "work"
HEAD, BEFORE, BASE = (digit * 40 for digit in "123")
VERSION = "a" * 64
PATH = "docs/plans/example.md"
AGENT = {"kind": "api", "mode": "agent", "source_thread_id": "agent-thread"}
DEVICE = {"kind": "device", "device_id": "verified-device"}


def event(event_type, seq=1, actor=AGENT, **payload):
    return {
        "id": f"00000000-0000-4000-8000-{seq:012}", "sequence": seq,
        "event_type": event_type, "actor": actor, "source_matches": True,
        "payload": {"repo_root": ROOT, "branch_name": BRANCH, **payload},
    }


def proposed(seq=1, **payload):
    fields = {"kind": "proposed", "plan_kind": "implementation",
              "plan_path": PATH, "plan_version": VERSION, **payload}
    return event("SoftwareFactoryPlanProposed", seq, **fields)


def approved(proposal, seq=3, actor=DEVICE, card_answered_sequence=None, **updates):
    payload = {"proposal_id": proposal["id"], "plan_path": PATH,
               "plan_version": VERSION, "scope": "implement", **updates}
    row = event("SoftwareFactoryPlanApproved", seq, actor, **payload)
    row["card_answered_sequence"] = (
        seq - 1 if card_answered_sequence is None else card_answered_sequence
    )
    return row


def hardened(seq=4, **updates):
    return event("HardeningPassed", seq, **{"commit_sha": HEAD, "tier": "full", **updates})


class PolicyTest(unittest.TestCase):
    def setUp(self):
        self.db = Mock(return_value={"events": [], "plan": None, "harden": None, "applied": 0})
        self.read_plan = Mock(return_value=VERSION)
        self.plan = self.db.return_value
        self.payload = {"repo_root": ROOT, "branch_name": BRANCH, "files": ["src/example.rs"],
                        "commit_sha": HEAD, "snapshot_sha": HEAD,
                        "change_context": {"coding_agent_kind": "lucidos",
                                           "landing_files": [PATH]}}

    def traced(self, event_type="ChangeProposed", evidence=None, read_plan=None, **payload):
        return evaluate({"event_type": event_type, "payload": {**self.payload, **payload}},
                        evidence or self.db, read_plan or self.read_plan)

    def check(self, event_type="ChangeProposed", **payload):
        result = self.traced(event_type, **payload)
        result.pop("trace", None)
        return result

    def test_domain_plan_requires_card_answered_device_approval_for_latest_proposal_and_version(self):
        proposal = proposed()
        self.plan.update(events=[proposal, hardened()])
        for approval in (approved(proposal, actor=AGENT, actor_claim=DEVICE),
                         approved(proposal, proposal_id="unrelated-proposal"),
                         approved(proposal, plan_version="b" * 64),
                         approved(proposal, actor={**DEVICE, "device_id": ""}),
                         {**approved(proposal), "card_answered_sequence": None},
                         {**approved(proposal), "card_answered_sequence": True},
                         approved(proposal, card_answered_sequence=proposal["sequence"]),
                         approved(proposal, seq=3, card_answered_sequence=3),
                         approved(proposal, seq=3, card_answered_sequence=4)):
            with self.subTest(approval=approval):
                self.plan["events"] = [proposal, approval, hardened()]
                self.assertIn("awaits", self.check()["reason"])
        self.plan["events"] = [proposal, approved(proposal), hardened()]
        self.assertEqual(self.check(), {"answer": "allow"})
        self.read_plan.assert_called_with(ROOT, HEAD, PATH)
        self.read_plan.return_value = "b" * 64
        self.plan["plan"] = {"state": "planned"}
        self.assertIn("changed", self.check()["reason"])

    def test_design_plan_always_stays_plan_only_even_with_implement_scope(self):
        proposal = proposed(plan_kind="design")
        self.plan["events"] = [proposal, approved(proposal, scope="implement"), hardened()]
        self.assertIn("plan files alone", self.check()["reason"])
        self.assertEqual(self.check(files=[PATH]), {"answer": "allow"})
        bad_proposal = proposed(plan_kind="unknown")
        self.plan["events"] = [bad_proposal, approved(bad_proposal), hardened()]
        self.assertIn("could not verify", self.check()["reason"])
        # A design proposal cannot escalate to implementation through a fork variant.
        fork = "b" * 64
        escalated = proposed(
            plan_kind="design",
            variants=[{"plan_path": PATH, "plan_version": fork, "plan_kind": "implementation"}],
        )
        self.plan["events"] = [escalated, approved(escalated, plan_version=fork), hardened()]
        self.read_plan.return_value = fork
        self.assertIn("could not verify", self.check()["reason"])
        # An implementation proposal may narrow a specific variant to design-only.
        narrowed = proposed(
            plan_kind="implementation",
            variants=[{"plan_path": PATH, "plan_version": fork, "plan_kind": "design"}],
        )
        self.plan["events"] = [narrowed, approved(narrowed, plan_version=fork), hardened()]
        self.assertIn("plan files alone", self.check()["reason"])
        self.assertEqual(self.check(files=[PATH]), {"answer": "allow"})

    def test_only_the_selected_plan_fork_can_land(self):
        fork = "b" * 64
        proposal = proposed(variants=[{"plan_path": PATH, "plan_version": fork}])
        self.plan["events"] = [proposal, approved(proposal, plan_version=fork), hardened()]
        self.assertIn("changed", self.check()["reason"])
        self.read_plan.return_value = fork
        self.assertEqual(self.check(), {"answer": "allow"})
        # A later replay matching an earlier card answer cannot override a newer answer.
        first_answer = approved(proposal, seq=3, card_answered_sequence=2, plan_version=VERSION)
        second_answer = approved(proposal, seq=5, card_answered_sequence=4, plan_version=fork)
        replayed_first = approved(proposal, seq=7, card_answered_sequence=2, plan_version=VERSION)
        self.plan["events"] = [proposal, first_answer, second_answer, replayed_first, hardened(seq=8)]
        self.read_plan.return_value = fork
        self.assertEqual(self.check(), {"answer": "allow"})
        self.read_plan.return_value = VERSION
        self.assertIn("changed", self.check()["reason"])
        # Same-card MultiSelected replay cannot reorder past the later option.
        multi_a = approved(proposal, seq=3, card_answered_sequence=2, plan_version=VERSION)
        multi_b = approved(proposal, seq=4, card_answered_sequence=2, plan_version=fork)
        replay_a = approved(proposal, seq=7, card_answered_sequence=2, plan_version=VERSION)
        self.plan["events"] = [proposal, multi_a, multi_b, replay_a, hardened(seq=8)]
        self.read_plan.return_value = fork
        self.assertEqual(self.check(), {"answer": "allow"})
        # Answering two cards for the same proposal keeps each approval with its own answer.
        card1_a = approved(proposal, seq=3, card_answered_sequence=2, plan_version=VERSION)
        card2_b = approved(proposal, seq=5, card_answered_sequence=4, plan_version=fork)
        card2_a = approved(proposal, seq=6, card_answered_sequence=4, plan_version=VERSION)
        self.plan["events"] = [proposal, card1_a, card2_b, card2_a, hardened(seq=7)]
        self.read_plan.return_value = VERSION
        self.assertEqual(self.check(), {"answer": "allow"})
        self.read_plan.return_value = fork
        self.assertIn("changed", self.check()["reason"])
        # Non-string approval bindings are ignored rather than poisoning later valid approvals.
        malformed = approved(proposal, seq=3, card_answered_sequence=2,
                             plan_path=[PATH], plan_version={"sha": VERSION})
        valid = approved(proposal, seq=4, card_answered_sequence=2, plan_version=VERSION)
        self.plan["events"] = [proposal, malformed, valid, hardened(seq=5)]
        self.read_plan.return_value = VERSION
        self.assertEqual(self.check(), {"answer": "allow"})
        # Explicit JSON null for variants and coding_agent_kind must not break valid payloads.
        null_variants = proposed(variants=None)
        self.plan["events"] = [null_variants, approved(null_variants), hardened()]
        self.read_plan.return_value = VERSION
        self.assertEqual(self.check(), {"answer": "allow"})

    def test_revised_plan_needs_a_bound_tap_on_its_own_proposal(self):
        revised, edited = "c" * 64, "d" * 64
        first = proposed(seq=1)
        first_tap = approved(first, seq=3, card_answered_sequence=2)
        newest_legacy = {"state": "planned", "plan_path": PATH, "plan_version": revised}
        self.plan.update(plan=newest_legacy)
        self.read_plan.return_value = revised
        self.plan["events"] = [first, first_tap, hardened(seq=9)]
        self.assertIn("changed", self.check()["reason"],
                      "a newer legacy marker must not stand in for Factory evidence")
        second = proposed(seq=5, plan_version=revised)
        unbound = [
            [],
            [approved(first, seq=7, card_answered_sequence=6)],
            [approved(second, seq=7, card_answered_sequence=6, plan_version=VERSION)],
            [approved(second, seq=7, card_answered_sequence=6, plan_version=revised,
                      actor=AGENT)],
            [approved(second, seq=7, card_answered_sequence=4, plan_version=revised)],
        ]
        for later in unbound:
            with self.subTest(later=later):
                self.plan["events"] = [first, first_tap, second, *later, hardened(seq=9)]
                self.assertIn("awaits", self.check()["reason"])
        second_tap = approved(second, seq=7, card_answered_sequence=6, plan_version=revised)
        self.plan["events"] = [first, first_tap, second, second_tap, hardened(seq=9)]
        self.assertEqual(self.check(), {"answer": "allow"})
        later_only = approved(second, seq=7, card_answered_sequence=6, plan_version=revised,
                              scope="plan-only")
        self.plan["events"] = [first, first_tap, second, later_only, hardened(seq=9)]
        self.assertIn("plan files alone", self.check()["reason"])
        self.plan["events"] = [first, first_tap, second, second_tap, hardened(seq=9)]
        self.read_plan.return_value = edited
        self.assertIn("changed", self.check()["reason"])

    def test_apply_consumes_approved_plan_but_preserves_pending_proposal_for_next_round(self):
        proposal = proposed(seq=1)
        self.plan.update(events=[proposal, hardened(seq=7)], applied=2)
        self.assertIn("awaits", self.check()["reason"])
        self.plan["events"] = [proposal, approved(proposal, seq=4, card_answered_sequence=3),
                               hardened(seq=7)]
        self.assertEqual(self.check(), {"answer": "allow"})
        # Once approved before ChangeApplied, even a replayed approval cannot revive it.
        self.plan.update(
            events=[proposal, approved(proposal, seq=3, card_answered_sequence=2),
                    approved(proposal, seq=6, card_answered_sequence=2), hardened(seq=7)],
            applied=4,
        )
        self.assertIn("no implementation-plan marker", self.check()["reason"])

    def test_stale_domain_plan_cannot_fall_back_and_plan_only_uses_top_level_files(self):
        proposal = proposed()
        self.plan.update(events=[proposal, approved(proposal, scope="plan-only")],
                         plan={"state": "planned"})
        self.assertIn("plan files alone", self.check()["reason"])
        self.assertEqual(self.check(files=[PATH]), {"answer": "allow"})
        self.plan["applied"] = 3
        self.assertIn("no implementation-plan marker", self.check()["reason"])

    def test_acknowledgments_are_agent_only_snapshot_bound_and_bounded(self):
        for kind in ("acknowledged_simple", "bounded_security_fix"):
            with self.subTest(kind=kind):
                acknowledgment = event("SoftwareFactoryPlanProposed", kind=kind,
                                       commit_sha=HEAD, reason="Local fix",
                                       file_bound=["src/example.rs"])
                self.plan["events"] = [acknowledgment, hardened()]
                self.assertEqual(self.check(), {"answer": "allow"})
                self.assertIn("no implementation-plan marker", self.check(commit_sha=BEFORE)["reason"])
                if kind == "bounded_security_fix":
                    self.assertIn("bounded security-fix", self.check(files=["src/other.rs"])["reason"])
                self.plan["events"][0] = event("SoftwareFactoryPlanProposed", kind=kind,
                                               commit_sha=HEAD, reason=None,
                                               file_bound=["src/example.rs"])
                self.assertIn("no implementation-plan marker", self.check()["reason"])
                self.plan["events"][0] = {**acknowledgment, "actor": DEVICE}
                self.assertIn("no implementation-plan marker", self.check()["reason"])

    def test_exact_sha_and_full_tier_with_legacy_fallback_only_on_absence(self):
        self.plan.update(plan={"state": "acknowledged_simple"},
                         harden={"head_sha": HEAD, "tier": "full"})
        self.assertEqual(self.check(), {"answer": "allow"})
        for evidence in (hardened(commit_sha=BEFORE), hardened(tier="fast")):
            self.plan["events"] = [evidence]
            result = self.check()
            self.assertEqual(result["answer"], "refuse")
            self.assertEqual(result["action"]["prompt"], "/harden")
        self.plan["events"] = [hardened()]
        result = self.check("ChangeApplyRequested", snapshot_sha=BEFORE)
        self.assertEqual(result["answer"], "refuse")
        self.assertNotIn("action", result)
        self.assertNotIn("reenter_prompt", result)

    def test_wrong_repo_branch_or_unrelated_agent_cannot_certify(self):
        unrelated = {**hardened(5), "source_matches": False}
        self.plan.update(plan={"state": "acknowledged_simple"}, events=[
            hardened(repo_root="/example/other"), hardened(4, branch_name="other"), unrelated,
        ])
        self.assertEqual(self.check()["answer"], "refuse")

    def test_external_and_app_are_exempt_at_software_factory_hooks(self):
        for kind in ("app", "external"):
            self.assertEqual(self.check(change_context={"coding_agent_kind": kind}), {"answer": "allow"})
            self.assertEqual(
                self.check(coding_agent_kind=None, change_context={"coding_agent_kind": kind}),
                {"answer": "allow"},
            )
        self.db.assert_not_called()

    def test_carried_without_plan_allows_absent_file_but_refuses_symlink(self):
        self.plan.update(
            plan={"state": "planned", "plan_path": PATH, "plan_version": VERSION,
                  "carried_without_plan": True},
            harden={"head_sha": HEAD, "tier": "full"},
        )
        self.read_plan.return_value = None
        self.assertEqual(self.check(), {"answer": "allow"})
        self.read_plan.return_value = INVALID_PLAN
        self.assertIn("changed", self.check()["reason"])

    def test_hardening_carried_requires_exact_lane_hook_slug(self):
        self.plan.update(plan={"state": "acknowledged_simple"})
        carried = event("HardeningCarried", 4, actor={"kind": "event_hook", "slug": LANE_HOOK},
                        commit_sha=HEAD, tier="full")
        self.plan["events"] = [carried]
        self.assertEqual(self.check(), {"answer": "allow"})
        wrong_hook = {**carried, "actor": {"kind": "event_hook", "slug": "other-hook"}}
        self.plan["events"] = [wrong_hook]
        self.assertEqual(self.check()["answer"], "refuse")

    def test_lane_carry_requires_exact_before_full_batch_and_both_engine_facts(self):
        self.plan["events"] = [hardened(commit_sha=BEFORE)]
        catch_up = {"before_sha": BEFORE, "base_sha": BASE, "disjoint_paths": True,
                    "main_check_covered": True}
        lane = {"is_lane_batch": True, "remote": False, "member_snapshots": [BEFORE]}
        allowed = self.check("LaneLandingRequested", **lane, catch_up=catch_up)
        self.assertEqual(allowed["answer"], "allow")
        carried, = allowed["events"]
        self.assertEqual(carried["event_type"], "HardeningCarried")
        self.assertEqual(carried["payload"]["commit_sha"], HEAD)
        self.assertEqual(carried["payload"]["before_sha"], BEFORE)
        self.assertEqual(carried["payload"]["base_sha"], BASE)
        for key in ("disjoint_paths", "main_check_covered", "base_sha", "before_sha"):
            result = self.check("LaneLandingRequested", **lane, catch_up={**catch_up, key: False})
            self.assertEqual(result["answer"], "refuse")
            self.assertIn("reenter_prompt", result)
            self.assertNotIn("action", result)
        self.plan["events"] = [hardened(commit_sha=BEFORE, tier="fast")]
        self.assertEqual(self.check("LaneLandingRequested", **lane, catch_up=catch_up)["answer"], "refuse")

    def test_remote_handoff_is_exempt_but_remote_batch_needs_full_certificate(self):
        lane = {"remote": True, "member_snapshots": [BEFORE]}
        self.assertEqual(self.check("LaneLandingRequested", **lane, is_lane_batch=False), {"answer": "allow"})
        self.assertEqual(self.check("LaneLandingRequested", **lane, is_lane_batch=True)["answer"], "refuse")
        self.plan["events"] = [hardened()]
        self.assertEqual(self.check("LaneLandingRequested", **lane, is_lane_batch=True), {"answer": "allow"})

    def test_missing_facts_and_db_failure_do_not_allow(self):
        self.assertEqual(self.check("ChangeApplyRequested", snapshot_sha=None)["answer"], "refuse")
        self.db.side_effect = RuntimeError("not for output")
        self.assertNotIn("not for output", json.dumps(self.check()))
        self.assertEqual(self.check()["answer"], "refuse")

    def test_trace_names_the_evidence_each_verdict_selected(self):
        def ids(*rows):
            roles = {"SoftwareFactoryPlanProposed": "proposal",
                     "SoftwareFactoryPlanApproved": "approval",
                     "HardeningPassed": "certificate"}
            return {"evidence": [{"role": roles[row["event_type"]], "event_id": row["id"]}
                                 for row in rows]}

        first = proposed(seq=1)
        first_tap = approved(first, seq=3)
        certificate = hardened(seq=4)
        self.plan["events"] = [first, first_tap, certificate]
        self.assertEqual(self.traced("ChangeApplyRequested"),
                         {"answer": "allow", "trace": ids(first, first_tap, certificate)})
        self.read_plan.return_value = "b" * 64
        changed = self.traced("ChangeApplyRequested")
        self.assertIn("changed", changed["reason"])
        self.assertEqual(changed["trace"], ids(first, first_tap),
                         "a changed plan names the approval it compared against")
        self.read_plan.return_value = VERSION
        self.plan["events"] = [first, certificate]
        self.assertEqual(self.traced("ChangeApplyRequested")["trace"], ids(first))
        self.plan["events"] = [first, first_tap, hardened(seq=4, commit_sha=BEFORE)]
        stale = self.traced("ChangeApplyRequested")
        self.assertIn("full hardening certificate", stale["reason"])
        self.assertEqual(stale["trace"], ids(first, first_tap, self.plan["events"][2]))
        self.plan.update(events=[], plan={"state": "acknowledged_simple"},
                         harden={"head_sha": HEAD, "tier": "full"})
        self.assertEqual(self.traced("ChangeApplyRequested"), {"answer": "allow"},
                         "legacy markers select no evidence event")

    def test_trace_names_consumed_evidence_that_decided_a_refusal(self):
        proposal = proposed(seq=1)
        consumed_tap = approved(proposal, seq=3, card_answered_sequence=2)
        consumed_certificate = hardened(seq=4)
        self.plan.update(events=[proposal, consumed_tap, consumed_certificate],
                         harden={"head_sha": HEAD, "tier": "full"}, applied=5)
        result = self.traced("ChangeApplyRequested")
        self.assertIn("implementation-plan marker", result["reason"])
        self.assertEqual([e["event_id"] for e in result["trace"]["evidence"]],
                         [proposal["id"], consumed_tap["id"]])
        self.plan.update(events=[proposed(seq=6, kind="acknowledged_simple", commit_sha=HEAD,
                                          reason="Local fix"),
                                 consumed_certificate])
        result = self.traced("ChangeApplyRequested")
        self.assertIn("full hardening certificate", result["reason"],
                      "a consumed certificate never falls back to the legacy marker")
        self.assertEqual(result["trace"]["evidence"][-1],
                         {"role": "certificate", "event_id": consumed_certificate["id"]})

    @patch("scripts.plan_rule.subprocess.run")
    def test_a_database_failure_reports_only_its_category(self, run):
        url = "postgresql://agent:opaque-secret@db.example.com:5432/workspace"
        failures = [
            subprocess.CalledProcessError(2, ["psql"], output=f"FATAL: {url}",
                                          stderr=f"could not connect to {url}"),
            subprocess.TimeoutExpired(["psql"], 7, output=url),
            OSError(f"psql not found for {url}"),
        ]
        request = {"event_type": "ChangeApplyRequested", "payload": self.payload}
        with patch.dict("os.environ", {"LUCIDOS_DATABASE_URL": url}):
            for failure in failures:
                with self.subTest(failure=type(failure).__name__):
                    run.side_effect = failure
                    result = evaluate(request, read_plan=self.read_plan)
                    self.assertEqual(result["trace"], {"failure": "database"})
                    self.assertIn("could not read or verify", result["reason"])
                    for secret in ("opaque-secret", "db.example.com", "FATAL"):
                        self.assertNotIn(secret, json.dumps(result))
            run.side_effect = None
            run.return_value.stdout = f"not json {url}"
            result = evaluate(request, read_plan=self.read_plan)
        self.assertEqual(result["trace"], {"failure": "database"})
        self.assertNotIn("opaque-secret", json.dumps(result))

    def test_a_git_failure_reports_only_its_category(self):
        proposal = proposed()
        self.plan["events"] = [proposal, approved(proposal), hardened()]
        result = self.traced("ChangeApplyRequested", read_plan=committed_plan)
        self.assertEqual(result["answer"], "refuse")
        self.assertEqual(result["trace"]["failure"], "git")
        self.assertNotIn("fatal", json.dumps(result).lower())

    def test_malformed_evidence_reports_only_its_category(self):
        proposal = proposed()
        for rows in ({"events": [{"sequence": 1}], "plan": None, "harden": None, "applied": 0},
                     {"events": [proposal, approved(proposal)], "plan": None, "harden": None}):
            with self.subTest(rows=rows):
                self.db.return_value = rows
                result = self.traced("ChangeApplyRequested")
                self.assertEqual(result["answer"], "refuse")
                self.assertEqual(result["trace"]["failure"], "evidence")
        self.db.return_value = {"events": [], "applied": 0, "harden": None,
                                "plan": {"state": "planned", "plan_path": "../x",
                                         "plan_version": VERSION}}
        result = self.traced("ChangeApplyRequested", read_plan=committed_plan)
        self.assertEqual(result["trace"], {"failure": "evidence"},
                         "a plan path outside the repository is bad evidence, not a Git failure")

    def test_plan_status_flip_does_not_change_hash(self):
        self.assertEqual(plan_version(b"- **Status**: Proposed\r\nBody\n"),
                         plan_version(b"- **Status**: Approved\nBody\n"))
        self.assertNotEqual(plan_version(b"Body\n"), plan_version(b"Changed body\n"))

    def test_plan_read_uses_snapshot_not_live_head_and_refuses_symlinks(self):
        with TemporaryDirectory(dir=Path.cwd()) as directory:
            def git(*args):
                return subprocess.check_output(["git", "-C", directory, *args], text=True).strip()

            git("init", "-q")
            path = Path(directory, PATH)
            path.parent.mkdir(parents=True)
            path.write_bytes(b"First plan\n")
            git("add", PATH)
            git("-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "first")
            old = git("rev-parse", "HEAD")
            path.unlink()
            path.symlink_to("missing.md")
            git("add", PATH)
            git("-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "symlink")
            self.assertEqual(committed_plan(directory, old, PATH), plan_version(b"First plan\n"))
            self.assertEqual(committed_plan(directory, git("rev-parse", "HEAD"), PATH), INVALID_PLAN)
            self.assertIsNone(committed_plan(directory, old, "docs/plans/absent.md"))

    def test_parse_pg_env_supports_unix_socket_and_tls_params(self):
        socket_url = (
            "postgresql:///lucidos_dev?host=%2Ftmp%2Fpg%2Bsock&port=5432"
            "&user=lucidos_dev_agent&password=a%2Bb%21"
            "&options=-c%20default_transaction_read_only%3Don"
        )
        self.assertEqual(parse_pg_env(socket_url), {
            "PGHOST": "/tmp/pg+sock",
            "PGPORT": "5432",
            "PGDATABASE": "lucidos_dev",
            "PGUSER": "lucidos_dev_agent",
            "PGPASSWORD": "a+b!",
            "PGOPTIONS": "-c default_transaction_read_only=on",
            "PGCONNECT_TIMEOUT": "3",
        })
        tls_url = (
            "postgres://agent:pw@db.example.com:5433/ws"
            "?sslmode=verify-full&sslrootcert=%2Fetc%2Fssl%2Fca.pem"
        )
        env = parse_pg_env(tls_url)
        self.assertEqual(env["PGSSLMODE"], "verify-full")
        self.assertEqual(env["PGSSLROOTCERT"], "/etc/ssl/ca.pem")
        self.assertEqual(env["PGPORT"], "5433")
        with self.assertRaises(ValueError):
            parse_pg_env("postgresql:///lucidos_dev")

    @patch("scripts.plan_rule.subprocess.run")
    def test_database_read_uses_quoted_typed_parameters_and_no_url_in_argv(self, run):
        run.return_value.stdout = '{"events": []}'
        url = "postgresql://agent:opaque%21@localhost:5432/workspace?options=-c%20default_transaction_read_only%3Don"
        with patch.dict("os.environ", {"LUCIDOS_DATABASE_URL": url}):
            load_evidence("/example/repo'", "work'")
        (argv,), kwargs = run.call_args
        self.assertNotIn(url, str(argv))
        self.assertIn("repo=/example/repo'", argv)
        self.assertIn(":'repo'::text", kwargs["input"])
        self.assertIn("READ ONLY", kwargs["input"])
        self.assertIn("UserQuestionAnswered", kwargs["input"])
        self.assertIn("ans.sequence < e.sequence", kwargs["input"])
        self.assertIn("ORDER BY ans.sequence DESC LIMIT 1", kwargs["input"])
        self.assertNotIn("abs(ans.sequence - e.sequence)", kwargs["input"])
        self.assertEqual(kwargs["env"]["PGPASSWORD"], "opaque!")
