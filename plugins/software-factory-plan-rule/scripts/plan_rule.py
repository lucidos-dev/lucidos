import hashlib
import json
import os
import re
import subprocess
import sys
from urllib.parse import unquote, urlsplit


REFUSALS = {
    "ChangeApplyRequested": {
        "plan_only_code": (
            "This plan was approved for later, so only plan files may land. Remove the "
            "code changes or ask for implementation approval."
        ),
        "awaiting_approval": (
            "The implementation plan on this branch is awaiting approval. The user must "
            "approve the plan, after which the coding agent runs `lucidos planned "
            "approve` to unblock implementation. Approve the plan, then apply."
        ),
        "changed": (
            "The plan changed after approval. Ask the agent to restore the approved plan "
            "text and commit it, or submit the revised plan for approval."
        ),
        "unreadable": (
            "Lucidos could not verify the implementation plan. Ask the agent to check the "
            "branch before trying Apply again."
        ),
        "missing": (
            "No implementation-plan marker on this branch. Before applying, the coding "
            "agent must run the `implementation-plan` skill (records a plan for the user "
            "to approve) or `lucidos planned mark --simple \"<reason>\"` (acknowledges a "
            "local fix). Re-run the session to set the marker, then apply."
        ),
        "outside_bound": (
            "This branch carries a bounded security-fix marker and changes files outside "
            "the bound it named. Drop the extra files, re-run `lucidos planned mark "
            "--security-fix` with the full list, or write a plan and have the user "
            "approve it."
        ),
    },
    "ChangeProposed": {
        "plan_only_code": (
            "Lucidos held this change because approval for later covers plan files alone. "
            "Remove the code changes, or mark the plan again and ask for implementation "
            "approval. A re-ask is a new proposal: prepare its card with "
            "`factory_evidence.py plan-card`, the option-bound approval recipe in the "
            "`implementation-plan` skill."
        ),
        "awaiting_approval": (
            "Lucidos did not propose this branch's change. Its implementation plan still "
            "awaits the user's approval, so Apply would refuse it. Ask for approval with "
            "your question tool, `Approve` first. Prepare the card with "
            "`factory_evidence.py plan-card`, the option-bound approval recipe in the "
            "`implementation-plan` skill. Once the user approves, run `lucidos "
            "planned approve` and end your turn: Lucidos then proposes the change. If "
            "nobody can be asked (an unattended run), do not ask: end your turn with the "
            "`BLOCKED ON PLAN DECISION:` line the `implementation-plan` skill describes."
        ),
        "changed": (
            "Lucidos held this change because the committed plan changed after approval. "
            "Restore the approved plan text and commit it to reuse the existing approval. "
            "If the plan needs to change, mark the revised plan and ask for approval. A "
            "re-ask is a new proposal: prepare its card with `factory_evidence.py "
            "plan-card`, the option-bound approval recipe in the `implementation-plan` "
            "skill. Once the plan gate clears, end your turn to propose the change."
        ),
        "unreadable": (
            "Lucidos could not verify the implementation plan. Check the branch and "
            "committed plan file, then retry `lucidos planned state`. Once it reads "
            "SATISFIED, end your turn to propose the change."
        ),
        "missing": (
            "Lucidos did not propose this branch's change. The branch has commits but no "
            "implementation-plan marker, so Apply would refuse it. A marker is consumed "
            "when a change applies, so work after an Apply needs a new one. If the work "
            "is complex, run the `implementation-plan` skill and ask for approval with "
            "your question tool. If it is a genuinely local fix, run `lucidos planned "
            "mark --simple \"<one-line reason>\"`. Then end your turn: Lucidos then "
            "proposes the change. If nobody can be asked (an unattended run), follow that "
            "skill's unattended lanes instead."
        ),
        "outside_bound": (
            "Lucidos did not propose this branch's change. Its bounded security-fix "
            "marker names fewer files than the branch changes, so Apply would refuse it. "
            "Drop the extra files, or re-run `lucidos planned mark --security-fix` with "
            "the full list. If the fix is wider than the lane allows, take the blocked "
            "lane in the `implementation-plan` skill. Then end your turn."
        ),
    },
}


def verdict(context):
    if context["coding_agent_kind"] != "lucidos":
        return None

    marker = context["plan_marker"]
    state = marker["state"]
    if state != "present":
        return state

    kind = marker["kind"]
    files = context["landing_files"]
    if kind == "proposed":
        return "awaiting_approval"
    if kind == "plan_only":
        if files and all(path.startswith("docs/plans/") for path in files):
            return None
        return "plan_only_code"
    if kind == "bounded_security_fix":
        if files is None:
            return "unreadable"
        bound = set(marker["file_bound"] or ())
        if any(path not in bound and not path.startswith("docs/plans/") for path in files):
            return "outside_bound"
        return None
    if kind in ("planned", "acknowledged_simple"):
        return None
    raise ValueError(f"Unknown plan marker kind: {kind}")


PLAN_PROPOSED = "SoftwareFactoryPlanProposed"
PLAN_APPROVED = "SoftwareFactoryPlanApproved"
HARDENING_PASSED = "HardeningPassed"
HARDENING_CARRIED = "HardeningCarried"
LANE = "LaneLandingRequested"
LANE_HOOK = "software-factory-lane"
PROPOSAL = "ChangeProposed"
APPLY = "ChangeApplyRequested"
OLD_EVENTS = {"ChangeProposalChecked": PROPOSAL, "ChangeApplyChecked": APPLY}
ALLOW = {"answer": "allow"}
INVALID_PLAN = ""
PG_PARAM_ENV = {
    "sslmode": "PGSSLMODE",
    "sslrootcert": "PGSSLROOTCERT",
    "sslcert": "PGSSLCERT",
    "sslkey": "PGSSLKEY",
    "sslcrl": "PGSSLCRL",
    "options": "PGOPTIONS",
    "application_name": "PGAPPNAME",
    "connect_timeout": "PGCONNECT_TIMEOUT",
    "target_session_attrs": "PGTARGETSESSIONATTRS",
    "passfile": "PGPASSFILE",
}

# The reserved actor slot is owned by SystemEvent::to_payload. Split it out at
# the storage boundary; code below never reads an actor from evidence payloads.
EVIDENCE_SQL = """
BEGIN READ ONLY;
SET LOCAL statement_timeout = '3s';
WITH subject AS (SELECT :'repo'::text AS root, :'branch'::text AS branch),
evidence AS MATERIALIZED (
    SELECT e.id, e.sequence, e.event_type, e.payload->'actor' AS actor,
           e.payload - 'actor' AS payload,
           COALESCE((SELECT started.payload->>'branch' = s.branch
                       AND COALESCE(started.payload->>'coding_agent_kind', 'lucidos') = 'lucidos'
                     FROM public.events started
                     WHERE started.thread_id = CASE
                           WHEN e.payload->'actor'->>'source_thread_id' ~*
                                '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
                           THEN (e.payload->'actor'->>'source_thread_id')::uuid END
                       AND started.event_type = 'SessionStarted' AND started.sequence < e.sequence
                     ORDER BY started.sequence DESC LIMIT 1), false) AS source_matches,
           CASE WHEN e.event_type = 'SoftwareFactoryPlanApproved'
                 AND jsonb_typeof(e.payload->'proposal_id') = 'string'
                 AND jsonb_typeof(e.payload->'plan_path') = 'string'
                 AND jsonb_typeof(e.payload->'plan_version') = 'string'
                 AND jsonb_typeof(e.payload->'scope') = 'string' THEN (
               SELECT ans.sequence
               FROM public.events ans
               JOIN public.events asked
                 ON asked.event_type = 'UserQuestionAsked'
                AND asked.thread_id = ans.thread_id
                AND asked.payload->>'tool_use_id' = ans.payload->>'tool_use_id'
                AND asked.sequence < ans.sequence
               CROSS JOIN LATERAL jsonb_array_elements(
                   CASE WHEN jsonb_typeof(asked.payload->'options') = 'array'
                        THEN asked.payload->'options' ELSE '[]'::jsonb END
               ) AS opt
               WHERE ans.event_type = 'UserQuestionAnswered'
                 AND ans.sequence < e.sequence
                 AND ans.created BETWEEN e.created - interval '60 seconds'
                                     AND e.created + interval '60 seconds'
                 AND ans.payload->'actor'->>'kind' = 'device'
                 AND ans.payload->'actor'->>'device_id' = e.payload->'actor'->>'device_id'
                 AND (
                     (ans.payload->'answer'->>'kind' = 'Selected'
                      AND ans.payload->'answer'->>'option_id' = opt->>'id')
                     OR (ans.payload->'answer'->>'kind' = 'MultiSelected'
                         AND jsonb_typeof(ans.payload->'answer'->'option_ids') = 'array'
                         AND (ans.payload->'answer'->'option_ids') ? (opt->>'id'))
                 )
                 AND opt->'emits'->>'event_type' = 'SoftwareFactoryPlanApproved'
                 AND jsonb_typeof(opt->'emits'->'payload'->'repo_root') = 'string'
                 AND jsonb_typeof(opt->'emits'->'payload'->'branch_name') = 'string'
                 AND jsonb_typeof(opt->'emits'->'payload'->'proposal_id') = 'string'
                 AND jsonb_typeof(opt->'emits'->'payload'->'plan_path') = 'string'
                 AND jsonb_typeof(opt->'emits'->'payload'->'plan_version') = 'string'
                 AND jsonb_typeof(opt->'emits'->'payload'->'scope') = 'string'
                 AND opt->'emits'->'payload'->>'repo_root' = s.root
                 AND opt->'emits'->'payload'->>'branch_name' = s.branch
                 AND opt->'emits'->'payload'->>'proposal_id' = e.payload->>'proposal_id'
                 AND opt->'emits'->'payload'->>'plan_path' = e.payload->>'plan_path'
                 AND opt->'emits'->'payload'->>'plan_version' = e.payload->>'plan_version'
                 AND opt->'emits'->'payload'->>'scope' = e.payload->>'scope'
               ORDER BY ans.sequence DESC LIMIT 1
           ) END AS card_answered_sequence
    FROM public.events e, subject s
    WHERE e.aggregate = 'domain'
      AND e.aggregate_id IN ('SoftwareFactoryPlanProposed', 'SoftwareFactoryPlanApproved',
                             'HardeningPassed', 'HardeningCarried')
      AND e.payload->>'repo_root' = s.root AND e.payload->>'branch_name' = s.branch
), proposed_changes AS MATERIALIZED (
    SELECT DISTINCT p.payload->>'change_id' AS id, p.thread_id
    FROM public.events p, subject s
    WHERE EXISTS (SELECT 1 FROM evidence)
      AND p.event_type = 'ChangeProposed'
      AND p.payload->>'repo_root' = s.root AND p.payload->>'branch_name' = s.branch
), applied AS (
    SELECT max(a.sequence) AS sequence
    FROM proposed_changes p JOIN public.events a
      ON a.event_type = 'ChangeApplied' AND a.payload->>'change_id' = p.id AND a.thread_id = p.thread_id
)
SELECT jsonb_build_object(
    'events', COALESCE((SELECT jsonb_agg(to_jsonb(e) ORDER BY e.sequence)
                       FROM evidence e), '[]'::jsonb),
    'applied', COALESCE((SELECT sequence FROM applied), 0),
    'plan', (SELECT to_jsonb(p) FROM subject s JOIN public.planned_branches p
             ON p.repo_root = s.root AND p.branch_name = s.branch),
    'harden', (SELECT to_jsonb(h) FROM subject s JOIN public.hardened_branches h
               ON h.repo_root = s.root AND h.branch_name = s.branch)
);
COMMIT;
"""


def parse_pg_env(url_text):
    # Match lucidos-pg-url: support both TCP authority and Unix-socket query URLs.
    url = urlsplit(url_text)
    if url.scheme not in ("postgres", "postgresql"):
        raise ValueError("Invalid agent database configuration")
    params = {}
    for pair in url.query.split("&"):
        if not pair:
            continue
        key, _, value = pair.partition("=")
        params[unquote(key)] = unquote(value)
    host = params.get("host") or (unquote(url.hostname) if url.hostname else "")
    database = unquote(url.path.lstrip("/"))
    port = params.get("port") or (str(url.port) if url.port is not None else "5432")
    if not host or not database or not port.isdigit() or not (1 <= int(port) <= 65535):
        raise ValueError("Invalid agent database configuration")
    user = (params["user"] if "user" in params
            else unquote(url.username) if url.username is not None else None)
    password = (params["password"] if "password" in params
                else unquote(url.password) if url.password is not None else None)
    pg_env = {"PGHOST": host, "PGPORT": port, "PGDATABASE": database}
    if user:
        pg_env["PGUSER"] = user
    if password is not None and "passfile" not in params:
        pg_env["PGPASSWORD"] = password
    for key, var in PG_PARAM_ENV.items():
        if key in params:
            pg_env[var] = params[key]
    pg_env.setdefault("PGCONNECT_TIMEOUT", "3")
    return pg_env


class SourceFailure(Exception):
    """A read that failed at its source. Only the category leaves this process."""

    def __init__(self, category):
        super().__init__(category)
        self.category = category


def load_evidence(repo, branch):
    # libpq takes credentials through its environment, never argv. Discard
    # inherited libpq overrides so only LUCIDOS_DATABASE_URL governs connection.
    try:
        env = {key: val for key, val in os.environ.items()
               if not key.startswith("PG") and key != "LUCIDOS_DATABASE_URL"}
        env.update(parse_pg_env(os.environ["LUCIDOS_DATABASE_URL"]))
        result = subprocess.run(
            ["psql", "-XqwAt", "-v", "ON_ERROR_STOP=1", "-v", f"repo={repo}",
             "-v", f"branch={branch}", "-f", "-"],
            env=env, input=EVIDENCE_SQL, text=True, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, check=True, timeout=7,
        )
        return json.loads(result.stdout)
    except (KeyError, ValueError, OSError, subprocess.SubprocessError):
        raise SourceFailure("database") from None


def is_oid(value):
    return isinstance(value, str) and re.fullmatch(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", value) is not None


def string_list(value):
    return isinstance(value, list) and all(isinstance(item, str) for item in value)


def relative_path(path):
    return (isinstance(path, str) and "\\" not in path and "\0" not in path
            and all(part not in ("", ".", "..") for part in path.split("/")))


def plan_version(blob):
    # Match the legacy marker's status-normalized SHA-256. Every other byte
    # (including newlines on other lines) is part of the approved version.
    lines = blob.decode("utf-8").split("\n")
    for i, line in enumerate(lines):
        if line.rstrip() in ("- **Status**: Proposed", "- **Status**: Approved"):
            lines[i] = "- **Status**: Approved"
            break
    return hashlib.sha256("\n".join(lines).encode("utf-8")).hexdigest()


def git_object(repo, *args):
    # Do not read the live branch or the working-tree file, or follow symlinks.
    env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    env["GIT_NO_REPLACE_OBJECTS"] = "1"
    try:
        return subprocess.run(["git", "-C", repo, *args], env=env, check=True, timeout=5,
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL).stdout
    except (OSError, subprocess.SubprocessError):
        raise SourceFailure("git") from None


def plan_blob(repo, sha, path):
    """Return the plan's Git blob id at `sha`, as the legacy `PlanProposed` records it."""
    if not is_oid(sha) or not relative_path(path):
        raise ValueError("Invalid plan lookup")
    entry = git_object(repo, "--literal-pathspecs", "ls-tree", "-z", sha, "--", path)
    if not entry:
        return None
    header = entry.split(b"\t", 1)[0].decode("ascii", errors="replace").split()
    if len(header) != 3:
        return INVALID_PLAN
    mode, kind, oid = header
    if mode not in ("100644", "100755") or kind != "blob" or not is_oid(oid):
        return INVALID_PLAN
    return oid


def committed_plan(repo, sha, path):
    oid = plan_blob(repo, sha, path)
    if not oid:
        return oid
    try:
        return plan_version(git_object(repo, "cat-file", "blob", oid))
    except UnicodeDecodeError:
        return INVALID_PLAN


def agent(event):
    actor = event.get("actor") or {}
    return (actor.get("kind") == "api" and actor.get("mode") == "agent"
            and event.get("source_matches") is True)


def device(event):
    actor = event.get("actor") or {}
    return actor.get("kind") == "device" and bool(actor.get("device_id"))


def card_approval(event):
    return device(event) and type(event.get("card_answered_sequence")) is int


def marker_verdict(marker, files):
    return verdict({"coding_agent_kind": "lucidos", "plan_marker": marker, "landing_files": files})


def plan_hold(rows, events, repo, sha, files, read_plan, selected):
    """Return the hold, if any. Append each evidence event it relied on to `selected`."""
    proposals = [e for e in events if e["event_type"] == PLAN_PROPOSED and agent(e)]
    if not proposals:
        # An attested approval without its proposal cannot lower the gate.
        if any(e["event_type"] == PLAN_APPROVED and card_approval(e) for e in events):
            return "missing"
        legacy = rows["plan"]
        if legacy is None:
            return "missing"
        kind = legacy["state"]
        path, version = legacy.get("plan_path"), legacy.get("plan_version")
        if path is not None and version is not None:
            current = read_plan(repo, sha, path)
            if current != version and not (current is None and legacy.get("carried_without_plan")):
                return "changed" if kind in ("planned", "plan_only") else "missing"
        return marker_verdict({"state": "present", "kind": kind,
                               "file_bound": legacy.get("files")}, files)

    latest = proposals[-1]
    selected.append(latest)
    payload = latest["payload"]
    kind = payload.get("kind")
    if kind in ("acknowledged_simple", "bounded_security_fix"):
        if latest["sequence"] <= rows["applied"]:
            return "missing"
        reason = payload.get("reason")
        if payload.get("commit_sha") != sha or not isinstance(reason, str) or not reason.strip():
            return "missing"
        bound = payload.get("file_bound")
        if kind == "bounded_security_fix" and not (
            string_list(bound) and 0 < len(bound) <= 10 and all(map(relative_path, bound))
        ):
            return "unreadable"
        return marker_verdict({"state": "present", "kind": kind, "file_bound": bound}, files)
    if kind != "proposed":
        return "unreadable"

    default_plan_kind = payload.get("plan_kind")
    if default_plan_kind not in ("implementation", "design"):
        return "unreadable"
    variants = payload.get("variants")
    if variants is None:
        variants = []
    if not isinstance(variants, list) or not all(isinstance(item, dict) for item in variants):
        return "unreadable"

    def plan_binding(fields):
        path, version = fields.get("plan_path"), fields.get("plan_version")
        return (path, version) if isinstance(path, str) and isinstance(version, str) else None

    bindings = {}
    for item in (payload, *variants):
        binding = plan_binding(item)
        item_kind = item.get("plan_kind")
        if item_kind is None:
            item_kind = default_plan_kind
        if (binding is None or not relative_path(binding[0])
                or not re.fullmatch(r"[0-9a-f]{64}", binding[1])
                or item_kind not in ("implementation", "design")
                or (default_plan_kind == "design" and item_kind != "design")):
            return "unreadable"
        if binding in bindings and bindings[binding] != item_kind:
            return "unreadable"
        bindings[binding] = item_kind

    matched = [
        e for e in events
        if e["event_type"] == PLAN_APPROVED
        and e["sequence"] > latest["sequence"]
        and card_approval(e)
        and latest["sequence"] < e["card_answered_sequence"] < e["sequence"]
        and e["payload"].get("proposal_id") == latest["id"]
        and plan_binding(e["payload"]) in bindings
    ]
    # Keep only the first approval after each (card answer, binding, scope) so a
    # later POST /events/emit replay cannot reuse an earlier answer to win.
    by_answer = {}
    for e in matched:
        scope = e["payload"].get("scope")
        key = (e["card_answered_sequence"], plan_binding(e["payload"]),
               scope if isinstance(scope, str) else None)
        prev = by_answer.get(key)
        if prev is None or e["sequence"] < prev["sequence"]:
            by_answer[key] = e
    approvals = list(by_answer.values())
    # Like consume_plan_marker, an older Apply consumes an already-approved plan
    # but preserves a pending proposal recorded for the next round.
    consumed = [e for e in approvals
                if e["sequence"] <= rows["applied"] or e["card_answered_sequence"] <= rows["applied"]]
    if consumed:
        selected.append(consumed[-1])
        return "missing"
    if not approvals:
        return "awaiting_approval"
    chosen = max(approvals, key=lambda e: (e["card_answered_sequence"], e["sequence"]))
    selected.append(chosen)
    approval = chosen["payload"]
    binding = plan_binding(approval)
    path, version = binding
    if read_plan(repo, sha, path) != version:
        return "changed"
    scope = approval.get("scope")
    if scope not in ("implement", "plan-only"):
        return "unreadable"
    marker_kind = (
        "planned"
        if scope == "implement" and default_plan_kind == "implementation"
        and bindings[binding] == "implementation"
        else "plan_only"
    )
    return marker_verdict({"state": "present", "kind": marker_kind}, files)


def certificate(rows, events):
    certs = [e for e in events if
             (e["event_type"] == HARDENING_PASSED and agent(e)) or
             (e["event_type"] == HARDENING_CARRIED
              and e.get("actor") == {"kind": "event_hook", "slug": LANE_HOOK})]
    if not certs:
        legacy = rows["harden"] or {}
        return legacy.get("head_sha"), legacy.get("tier"), None
    latest = certs[-1]
    if latest["sequence"] <= rows["applied"]:
        return None, None, latest
    payload = latest["payload"]
    return payload.get("commit_sha"), payload.get("tier"), latest


EVIDENCE_ROLES = {PLAN_PROPOSED: "proposal", PLAN_APPROVED: "approval",
                  HARDENING_PASSED: "certificate", HARDENING_CARRIED: "certificate"}
UUID = re.compile(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}")


def traced(answer, selected=(), failure=None):
    """Attach the engine's typed trace: evidence event IDs and a failure category only."""
    evidence = [{"role": EVIDENCE_ROLES[e["event_type"]], "event_id": e["id"]}
                for e in selected
                if isinstance(e.get("id"), str) and UUID.fullmatch(e["id"])]
    trace = {**({"evidence": evidence} if evidence else {}),
             **({"failure": failure} if failure else {})}
    return {**answer, "trace": trace} if trace else answer


def refuse(event_type, reason, label=None, prompt=None):
    answer = {"answer": "refuse", "reason": reason}
    if prompt and event_type in (PROPOSAL, LANE):
        answer["reenter_prompt"] = prompt
    if label and prompt and event_type == PROPOSAL:
        answer["action"] = {"label": label, "prompt": prompt}
    return answer


def evaluate(request, evidence=load_evidence, read_plan=committed_plan):
    event_type, payload = request["event_type"], request["payload"]
    context = payload.get("change_context") or {}
    if event_type in OLD_EVENTS:
        hold = verdict(context)
        return refuse(event_type, REFUSALS[OLD_EVENTS[event_type]][hold]) if hold else ALLOW
    if event_type not in (PROPOSAL, APPLY, LANE):
        return refuse(event_type, "Unsupported Software Factory asking site.")
    agent_kind = payload.get("coding_agent_kind")
    if agent_kind is None:
        agent_kind = context.get("coding_agent_kind")
    if agent_kind in ("app", "external"):
        return ALLOW

    lane = event_type == LANE
    batch = lane and payload.get("is_lane_batch") is True
    if lane and (type(payload.get("is_lane_batch")) is not bool or type(payload.get("remote")) is not bool):
        return refuse(event_type, "The landing request is missing its trusted lane facts.")
    # Remote handoff snapshots were checked in the source workspace. No local
    # certificates travel with them. A remote integration batch still needs full hardening.
    if lane and not batch and payload["remote"]:
        return ALLOW

    sha = payload.get("snapshot_sha" if event_type == APPLY else "commit_sha")
    root, branch, files = (payload.get(key) for key in ("repo_root", "branch_name", "files"))
    if (not isinstance(root, str) or not os.path.isabs(root) or not isinstance(branch, str)
            or not branch or not is_oid(sha) or (not batch and not string_list(files))):
        return refuse(event_type, "Software Factory could not verify the exact change snapshot.")
    selected = []
    try:
        repo = os.path.realpath(root)
        rows = evidence(repo, branch)
        events = sorted((e for e in rows["events"] if e["payload"].get("repo_root") == repo
                         and e["payload"].get("branch_name") == branch), key=lambda e: e["sequence"])
        if not batch:
            hold = plan_hold(rows, events, repo, sha, files, read_plan, selected)
            if hold:
                reason = REFUSALS[PROPOSAL if event_type == PROPOSAL else APPLY][hold]
                return traced(refuse(event_type, reason,
                                     "Resolve plan" if event_type == PROPOSAL else None,
                                     reason if event_type == PROPOSAL else None), selected)
            if files and all(path.startswith("docs/plans/") for path in files):
                return traced(ALLOW, selected)
        certified_sha, tier, source = certificate(rows, events)
        if source is not None:
            selected.append(source)
        if certified_sha == sha and tier == "full":
            return traced(ALLOW, selected)
        catch_up = payload.get("catch_up")
        members = payload.get("member_snapshots")
        if batch and isinstance(members, list) and members and isinstance(catch_up, dict):
            before, base = catch_up.get("before_sha"), catch_up.get("base_sha")
            if (is_oid(before) and is_oid(base) and len({sha, base, before}) == 3
                    and catch_up.get("disjoint_paths") is True and catch_up.get("main_check_covered") is True
                    and certified_sha == before and tier == "full"):
                return traced({**ALLOW, "events": [{"event_type": HARDENING_CARRIED, "payload": {
                    "repo_root": repo, "branch_name": branch, "commit_sha": sha, "tier": "full",
                    "before_sha": before, "base_sha": base,
                    "source_event_id": source["id"] if source else None,
                    "summary": "Carried full hardening across a covered, disjoint lane catch-up.",
                }}]}, selected)
    except (SourceFailure, KeyError, ValueError, TypeError, AttributeError, OSError, RuntimeError,
            subprocess.SubprocessError) as failure:
        # libpq/git details may contain sensitive values. Forward only the category.
        category = failure.category if isinstance(failure, SourceFailure) else "evidence"
        return traced(refuse(event_type, "Software Factory could not read or verify policy evidence."),
                      selected, category)
    return traced(refuse(event_type, "This exact snapshot needs a full hardening certificate.",
                         "Harden", "/harden" if event_type != LANE or batch else None), selected)


def main():
    print(json.dumps(evaluate(json.load(sys.stdin))))


if __name__ == "__main__":
    main()
