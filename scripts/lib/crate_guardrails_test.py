"""Hermetic CLI fixtures for the crate tier, size, and graph gates."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]


class Fixture(unittest.TestCase):
    def setUp(self):
        (SCRIPTS.parent / "target").mkdir(exist_ok=True)
        directory = tempfile.TemporaryDirectory(dir=SCRIPTS.parent / "target")
        self.addCleanup(directory.cleanup)
        self.repo = Path(directory.name)
        env = {key: value for key, value in os.environ.items()
               if not key.startswith("GIT_")}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                   PATH=f"{self.repo}:{env['PATH']}")
        self.env = env
        self.git("init", "-q", "-b", "main")
        self.write("cargo", "#!/bin/sh\ncat metadata.json\n").chmod(0o755)
        self.packages = []
        self.write("crates/crate-tiers.tsv", "")

    def write(self, path, text):
        full = self.repo / path
        full.parent.mkdir(parents=True, exist_ok=True)
        full.write_text(text)
        return full

    def git(self, *args):
        subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                        *args], cwd=self.repo, env=self.env, check=True, capture_output=True)

    def package(self, name, *edges, kinds=("lib",)):
        crate = f"crates/{name}"
        self.packages.append({
            "id": name,
            "name": name,
            "manifest_path": str(self.repo / crate / "Cargo.toml"),
            "dependencies": [{"name": dep, "kind": kind,
                              "path": str(self.repo / "crates" / dep)} for dep, kind in edges],
            "targets": [{"name": target, "kind": [target],
                         "src_path": str(self.repo / crate / path)}
                        for target, path in [("lib", "src/lib.rs"), ("bin", "src/bin/example.rs"),
                                             ("test", "tests/feature.rs")]
                        if target in kinds],
        })

    def run_check(self, name, *args, failure=None):
        self.write("metadata.json", json.dumps({
            "packages": self.packages,
            "workspace_members": [item["id"] for item in self.packages],
        }))
        result = subprocess.run([SCRIPTS / f"check-crate-{name}.sh", *args], cwd=self.repo,
                                env=self.env, capture_output=True, text=True)
        if failure:
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn(failure, result.stderr)
        else:
            self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout


class TierTests(Fixture):
    def test_dependency_boundaries(self):
        self.package("lucidos-low", ("lucidos-sibling", "dev"),
                     ("lucidos-leaf", None), ("lucidos-higher", "build"))
        self.package("lucidos-sibling")
        self.package("lucidos-leaf")
        self.package("lucidos-higher")
        self.package("lucidos-gateway", ("lucidos-core", None))
        self.package("lucidos-core")
        self.package("lucidos-engine-bin", ("lucidos-leaf", None))
        self.write("crates/crate-tiers.tsv", """lucidos-low	0	engine
lucidos-sibling	0	engine
lucidos-leaf	7	leaf
lucidos-higher	1	engine
lucidos-gateway	4
lucidos-core	2	engine
lucidos-engine-bin	8	engine
""")
        for reason in ("lucidos-sibling (dev): tier 0", "lucidos-higher (build): tier 0",
                       "only lucidos-engine-bin may depend on a leaf",
                       "lucidos-gateway -> lucidos-core (normal): non-engine"):
            self.run_check("tiers", failure=reason)
        self.packages[0]["dependencies"].clear()
        self.packages[4]["dependencies"].clear()
        self.run_check("tiers")
        self.package("lucidos-unclassified")
        self.run_check("tiers", failure="lucidos-unclassified: missing tier")


class SizeTests(Fixture):
    def test_standalone_test_counts_shared_modules(self):
        self.package("lucidos-example", kinds=("test",))
        path = "crates/lucidos-example/tests"
        self.write("crates/crate-size-ceilings.tsv", "")
        self.write(f"{path}/feature.rs", '#[path = "support/start.rs"]\nmod support;\n')
        self.write(f"{path}/support/start.rs", "mod nested;\n")
        self.write(f"{path}/support/nested.rs", "\n" * 50_000)
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")
        # Between soft target (50k) and hard ceiling (55k) passes with a soft notice.
        out = self.run_check("size")
        self.assertIn("1 over soft target: lucidos-example 50003/50000", out)
        # Crossing the 55k hard ceiling fails.
        self.write(f"{path}/support/nested.rs", "\n" * 55_000)
        self.run_check("size", failure="test (test): 55003 lines exceeds 55000")

    def test_targets_and_ratchet(self):
        self.package("lucidos-example", kinds=("lib", "bin"))
        path = "crates/lucidos-example/src"
        ceiling = "crates/crate-size-ceilings.tsv"
        self.write(ceiling, "lucidos-example\t62000\n")
        self.write(f"{path}/lib.rs", "\n" * 61_000)
        binary = self.write(f"{path}/bin/example.rs", "\n" * 50_000)
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")
        self.run_check("size")
        self.run_check("size", "--reset", "lucidos-example")
        self.assertIn("lucidos-example\t67100", (self.repo / ceiling).read_text())
        self.run_check("size")
        self.write(ceiling, "lucidos-example\t67101\n")
        self.run_check("size", failure="ceiling rose from 62000 to 67101, past 67100")
        self.write(ceiling, "lucidos-example\t62000\n")
        binary.write_text("\n" * 62_001)
        self.run_check("size", failure="bin (bin): 62001 lines exceeds 62000")
        self.run_check("size", "--reset", "lucidos-example")
        self.assertIn("lucidos-example\t68202", (self.repo / ceiling).read_text())
        self.run_check("size")
        # Once below the 55k hard cap, --reset drops the legacy ceiling row.
        binary.write_text("\n" * 50_000)
        self.write(f"{path}/lib.rs", "\n" * 54_999 + "last line")
        self.run_check("size", "--reset", "lucidos-example")
        self.assertNotIn("lucidos-example", (self.repo / ceiling).read_text())
        self.run_check("size")
        self.write(f"{path}/lib.rs", "\n" * 55_000 + "last line")
        self.run_check("size", failure="lib (lib): 55001 lines exceeds 55000")

    def test_kernel_budget_row_keeps_soft_target_and_burst_headroom(self):
        self.package("lucidos-engine", kinds=("lib",))
        path = "crates/lucidos-engine/src/lib.rs"
        ceiling = "crates/crate-size-ceilings.tsv"
        self.write(ceiling, "lucidos-engine\t120000\n")
        self.write(path, "\n" * 40_000)
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")

        # --reset keeps the kernel soft target row under 50k at size + 1%.
        self.run_check("size", "--reset", "lucidos-engine")
        self.assertIn("lucidos-engine\t40400", (self.repo / ceiling).read_text())
        self.run_check("size")

        # Even before landing on main (where main still holds 120000), --reset
        # refuses to raise a kernel budget already lowered in the working tree.
        self.write(path, "\n" * 40_500)
        self.run_check("size", "--reset", "lucidos-engine",
                       failure="reset would raise kernel budget from 40400 to 40905")
        self.write(path, "\n" * 40_000)
        self.git("add", "crates")
        self.git("commit", "-qm", "post-diet budget")

        # Small overrun above soft target (within +5% burst = 42,420) passes with notice.
        self.write(path, "\n" * 40_500)
        out = self.run_check("size")
        self.assertIn("1 over soft target: lucidos-engine 40500/40400", out)
        # --reset and raising the kernel row still fail.
        self.run_check("size", "--reset", "lucidos-engine",
                       failure="reset would raise kernel budget from 40400 to 40905")
        self.write(ceiling, "lucidos-engine\t40905\n")
        self.run_check("size", failure="kernel budget rose from 40400 to 40905")

        # Regrowth past the +5% burst hard ceiling (42,420) fails the size check.
        self.write(ceiling, "lucidos-engine\t40400\n")
        self.write(path, "\n" * 42_421)
        self.run_check("size", failure="lib (lib): 42421 lines exceeds 42420")

        # Deleting the kernel budget row is rejected.
        self.write(ceiling, "")
        self.run_check("size", failure="lucidos-engine: missing kernel budget row")

        # Shrinking further lets --reset ratchet the soft target down.
        self.write(ceiling, "lucidos-engine\t40400\n")
        self.write(path, "\n" * 38_000)
        self.run_check("size", "--reset", "lucidos-engine")
        self.assertIn("lucidos-engine\t38380", (self.repo / ceiling).read_text())
        self.run_check("size")

    def test_diff_aware_gate_allows_unrelated_branch_when_main_is_over_hard_cap(self):
        self.package("lucidos-big", kinds=("lib",))
        self.package("lucidos-other", kinds=("lib",))
        self.write("crates/crate-size-ceilings.tsv", "")
        self.write("crates/lucidos-big/src/lib.rs", "\n" * 56_000)
        self.write("crates/lucidos-other/src/lib.rs", "\n" * 100)
        self.git("add", "crates")
        self.git("commit", "-qm", "main already over hard cap")

        # An unrelated edit on a branch does not fail for main's pre-existing overrun.
        self.git("checkout", "-qb", "feature")
        self.write("crates/lucidos-other/src/lib.rs", "\n" * 120)
        out = self.run_check("size")
        self.assertIn("1 over soft target: lucidos-big 56000/50000", out)

        # Adding even one line to the already-over-ceiling target fails.
        self.write("crates/lucidos-big/src/lib.rs", "\n" * 56_001)
        self.run_check(
            "size",
            failure="lucidos-big lib (lib): 56001 lines exceeds 55000 (grew from 56000 on main)",
        )

    def test_diff_aware_baseline_counts_cross_crate_includes_and_rejects_repointed_targets(self):
        self.package("lucidos-shared", kinds=("lib",))
        self.package("lucidos-bin", kinds=("bin", "test"))
        self.write("crates/crate-size-ceilings.tsv", "")
        self.write("crates/lucidos-shared/Cargo.toml", "[package]\nname = \"lucidos-shared\"\n")
        self.write("crates/lucidos-shared/src/lib.rs", "\n" * 10)
        self.write("crates/lucidos-shared/tests/shared_cases.rs", "\n" * 1_000)
        self.write("crates/lucidos-bin/Cargo.toml",
                   "[package]\nname = \"lucidos-bin\"\n"
                   "[[bin]]\nname = \"bin\"\npath = \"src/bin/example.rs\"\n")
        self.write("crates/lucidos-bin/src/bin/example.rs", "\n" * 100)
        self.write("crates/lucidos-bin/src/huge.rs", "\n" * 56_000)
        self.write(
            "crates/lucidos-bin/tests/feature.rs",
            '#[path = "../../lucidos-shared/tests/shared_cases.rs"]\nmod shared;\n' + "\n" * 54_500,
        )
        self.git("add", "crates")
        self.git("commit", "-qm", "main with cross-crate include over hard cap")

        # Unrelated edit on a branch passes because main's baseline includes the sibling file.
        self.git("checkout", "-qb", "feature")
        self.write("crates/lucidos-shared/src/lib.rs", "\n" * 20)
        self.run_check("size")

        # Repointing a small binary to an existing >55k file on main must still fail.
        self.write("crates/lucidos-bin/Cargo.toml",
                   "[package]\nname = \"lucidos-bin\"\n"
                   "[[bin]]\nname = \"bin\"\npath = \"src/huge.rs\"\n")
        self.packages[1]["targets"][0]["src_path"] = str(self.repo / "crates/lucidos-bin/src/huge.rs")
        self.run_check("size", failure="lucidos-bin bin (bin): 56000 lines exceeds 55000")

    def test_size_json_reports_soft_and_hard_status(self):
        self.package("lucidos-engine", kinds=("lib",))
        self.package("lucidos-store", kinds=("lib",))
        self.package("lucidos-gateway", kinds=("bin",))
        self.write("crates/crate-size-ceilings.tsv",
                   "lucidos-engine\t44000\nlucidos-gateway\t95000\n")
        self.write("crates/lucidos-engine/src/lib.rs", "\n" * 44_500)
        self.write("crates/lucidos-store/src/lib.rs", "\n" * 56_000)
        self.write("crates/lucidos-gateway/src/bin/example.rs", "\n" * 90_000)
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")

        # --json exits 0 even when a crate is over hard ceiling.
        report = json.loads(self.run_check("size", "--json"))
        self.assertEqual(report["soft_cap"], 50_000)
        self.assertEqual(report["hard_cap"], 55_000)
        self.assertEqual(report["kernel_burst_percent"], 5)
        self.assertEqual(report["over_soft_count"], 3)
        self.assertEqual(report["over_hard_count"], 1)
        by_name = {c["name"]: c for c in report["crates"]}
        self.assertEqual(by_name["lucidos-engine"]["soft_target"], 44_000)
        self.assertEqual(by_name["lucidos-engine"]["hard_ceiling"], 46_200)
        self.assertTrue(by_name["lucidos-engine"]["over_soft"])
        self.assertFalse(by_name["lucidos-engine"]["over_hard"])
        self.assertTrue(by_name["lucidos-engine"]["is_kernel"])
        self.assertEqual(by_name["lucidos-store"]["over_soft_by"], 6_000)
        self.assertTrue(by_name["lucidos-store"]["over_hard"])
        self.assertEqual(by_name["lucidos-gateway"]["soft_target"], 50_000)
        self.assertEqual(by_name["lucidos-gateway"]["hard_ceiling"], 95_000)
        self.assertTrue(by_name["lucidos-gateway"]["over_soft"])
        self.assertFalse(by_name["lucidos-gateway"]["over_hard"])
        # Sorted by over_soft_by descending.
        self.assertEqual([c["name"] for c in report["crates"]],
                         ["lucidos-gateway", "lucidos-store", "lucidos-engine"])


class GraphTests(Fixture):
    def test_snapshot_counts_diamond_and_test_targets(self):
        base, left, right, top = "base", "lucidos-left", "lucidos-right", "lucidos-top"
        self.package(base)
        self.package(left, (base, "dev"))
        self.package(right, (base, "build"))
        self.package(top, (left, None), (right, None), kinds=("lib", "test"))
        self.packages[0]["dependencies"].append({"name": top, "kind": None, "path": None})
        self.write("crates/crate-tiers.tsv",
                   f"{base}\t0\n{left}\t1\n{right}\t1\n{top}\t2\n")
        for name, lines in [(base, 1), (left, 2), (right, 3), (top, 4)]:
            self.write(f"crates/{name}/src/lib.rs", "\n" * lines)
        self.write(f"crates/{top}/tests/feature.rs", "\n" * 5)
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")
        graph = json.loads(self.run_check("graph", "--json"))
        self.assertEqual(graph["crates"][base]["blast_radius"], 14)
        self.assertEqual(graph["crates"][base]["dependents"], [left, right, top])
        self.assertEqual(graph["crates"][top]["target_lines"], 9)
        self.assertEqual(graph["crates"][top]["change_commits"], 1)
        self.write(f"crates/{top}/tests/feature.rs", "next edit\n")
        self.git("add", "crates")
        self.git("commit", "-qm", "test edit")
        counts = json.loads(self.run_check("graph", "--json"))["crates"]
        self.assertEqual(counts[top]["change_commits"], 2)
        self.assertEqual(counts[base]["change_commits"], 1)
        self.assertEqual(graph["depth"], 2)
        self.assertEqual(graph["longest_path"], [top, left, base])
        self.assertIn({"from": left, "to": base, "kind": "dev"}, graph["edges"])
        self.assertEqual(len(graph["revision"]), 40)
        self.packages[-1]["dependencies"].pop()
        dev_only = json.loads(self.run_check("graph", "--json"))
        self.assertEqual(dev_only["crates"][base]["dependents"], [left, right])
        self.assertEqual(dev_only["depth"], 2)

    def test_dev_dependent_of_indirect_normal_dependent(self):
        base, mid, top, tests = "lucidos-base", "lucidos-mid", "lucidos-top", "lucidos-tests"
        self.package(base)
        self.package(mid, (base, None))
        self.package(top, (mid, None))
        self.package(tests, (top, "dev"), kinds=("test",))
        self.write("crates/crate-tiers.tsv", f"{base}\t0\n{mid}\t1\n{top}\t2\n{tests}\t3\n")
        self.write(f"crates/{mid}/src/lib.rs", "\n" * 2)
        self.write(f"crates/{top}/src/lib.rs", "\n" * 3)
        self.write(f"crates/{tests}/tests/feature.rs", "\n" * 5)
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")

        graph = json.loads(self.run_check("graph", "--json"))
        self.assertEqual(graph["crates"][base]["dependents"], [mid, tests, top])
        self.assertEqual(graph["crates"][base]["blast_radius"], 10)

    def test_dependents_ratchet(self):
        base, top, extra, leaf = "lucidos-base", "lucidos-top", "lucidos-extra", "lucidos-leaf"
        self.package(base)
        self.package(top, (base, "dev"), kinds=("test",))
        self.package(extra)
        self.write("crates/crate-tiers.tsv", f"{base}\t0\n{top}\t1\n{extra}\t1\n{leaf}\t1\n")
        source = self.write(f"crates/{top}/tests/feature.rs", "one\ntwo\n")
        baseline = "crates/crate-graph-baseline.tsv"
        self.write(baseline, f"depth\t1\n{base}\t{top}\n{extra}\t\n{top}\t\n")
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")
        self.run_check("graph")
        edge = {"name": base, "kind": None, "path": str(self.repo / "crates" / base)}

        source.write_text("one\ntwo\nthree\n")
        self.run_check("graph")
        self.packages[2]["dependencies"] = [edge]
        self.run_check("graph", failure=f"{base}: gained dependents {extra}")
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph", failure=f"{base}: gained dependents {extra}")
        self.packages[1]["dependencies"] = []
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph", failure=f"{base}: gained dependents {extra}")

        self.packages[1]["dependencies"] = [dict(edge, kind="dev")]
        self.packages[2]["dependencies"] = []
        self.package(leaf, (base, None))
        self.run_check("graph", failure=f"{base}: dependents differ from the baseline")
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph")
        self.write(baseline, "depth\t1\nlucidos-removed\t\n")
        self.run_check("graph", failure=f"{base}: missing dependents baseline")
        self.run_check("graph", failure="lucidos-removed: stale dependents baseline")

    def test_crate_renamed_in_place_is_not_extracted(self):
        base, old, new = "lucidos-base", "lucidos-old", "lucidos-new"
        self.package(base)
        self.package(old)
        self.write("crates/crate-tiers.tsv", f"{base}\t0\n{old}\t1\n{new}\t1\n")
        self.write(f"crates/{old}/Cargo.toml", "")
        baseline = "crates/crate-graph-baseline.tsv"
        self.write(baseline, f"depth\t0\n{base}\t\n{old}\t\n")
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")
        self.run_check("graph")

        self.packages[1].update(id=new, name=new, dependencies=[
            {"name": base, "kind": None, "path": str(self.repo / "crates" / base)}])
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph", failure=f"{base}: gained dependents {new}")

    def test_new_crate_cap_depth_and_cycle(self):
        base, mid, top = "lucidos-base", "lucidos-mid", "lucidos-top"
        self.package(top, kinds=("test",))
        self.write("crates/crate-tiers.tsv", f"{top}\t2\n")
        path = "crates/crate-graph-baseline.tsv"
        self.write(path, f"depth\t0\n{top}\t\n")
        source = self.write(f"crates/{top}/tests/feature.rs", "\n" * 150_001)
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")
        self.package(base)
        self.package(mid, (base, "build"))
        self.packages[0]["dependencies"] = self.packages[-1]["dependencies"].copy()
        self.write("crates/crate-tiers.tsv", f"{base}\t0\n{mid}\t1\n{top}\t2\n")
        self.write(path, self.run_check("graph", "--baseline"))
        self.run_check("graph", failure=f"{base}: new crate exceeds 150000")
        self.run_check("graph", failure="dependency depth rose from 0 to 1")
        source.write_text("\n" * 150_000)
        self.write(path, self.run_check("graph", "--baseline"))
        self.git("add", "crates")
        self.git("commit", "-qm", "depth-one baseline")
        self.run_check("graph")
        self.packages[0]["dependencies"] = [
            {"name": mid, "kind": None, "path": str(self.repo / "crates" / mid)}
        ]
        self.write(path, self.run_check("graph", "--baseline"))
        self.run_check("graph", failure="dependency depth rose from 1 to 2")
        self.packages[1]["dependencies"] = [
            {"name": top, "kind": "dev", "path": str(self.repo / "crates" / top)}
        ]
        self.run_check("graph", failure="workspace dependency cycle")

    def test_foundation_split_radius_exemption(self):
        base, core, engine, outside = "lucidos-base", "lucidos-core", "lucidos-engine", "lucidos-gateway"
        self.package(base)
        self.package(core, (base, None))
        self.package(engine, (core, None), kinds=("test",))
        self.package(outside, kinds=("test",))
        self.write(
            "crates/crate-tiers.tsv",
            f"{base}\t-3\n{core}\t2\tengine\n{engine}\t4\tengine\n{outside}\t4\n",
        )
        self.write(f"crates/{base}/src/lib.rs", "pub fn base() {}\n")
        self.write(f"crates/{core}/src/lib.rs", "pub fn core() {}\n")
        self.write(f"crates/{engine}/tests/feature.rs", "\n" * 150_001)
        self.write(f"crates/{outside}/tests/feature.rs", "\n" * 10)
        baseline = "crates/crate-graph-baseline.tsv"
        self.write(
            baseline,
            f"depth\t2\n{base}\t{core},{engine}\n{core}\t{engine}\n{engine}\t\n{outside}\t\n",
        )
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")
        self.run_check("graph")

        # A new tier 0..2 engine crate whose existing dependents stay inside
        # lucidos-core and its main dependents is exempt from the 150k cap.
        events = "lucidos-events"
        self.package(events)
        self.packages[1]["dependencies"] = [
            {"name": events, "kind": None, "path": str(self.repo / "crates" / events)}
        ]
        self.write(
            "crates/crate-tiers.tsv",
            f"{base}\t-3\n{events}\t0\tengine\n{core}\t2\tengine\n{engine}\t4\tengine\n{outside}\t4\n",
        )
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph")

        # An existing dependent outside lucidos-core's main dependents fails.
        self.packages[3]["dependencies"].append(
            {"name": events, "kind": None, "path": str(self.repo / "crates" / events)}
        )
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph", failure=f"{events}: new crate exceeds 150000")
        self.packages[3]["dependencies"].clear()

        # A new tier >= 3 crate over 150k still fails even with the same dependents.
        tier3 = "lucidos-mid"
        self.package(tier3, (core, None))
        self.packages[1]["dependencies"].clear()
        self.packages[2]["dependencies"] = [
            {"name": tier3, "kind": None, "path": str(self.repo / "crates" / tier3)}
        ]
        self.write(
            "crates/crate-tiers.tsv",
            f"{base}\t-3\n{events}\t0\tengine\n{core}\t2\tengine\n{tier3}\t3\tengine\n"
            f"{engine}\t4\tengine\n{outside}\t4\n",
        )
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph", failure=f"{tier3}: new crate exceeds 150000")

        # A new support crate (tier < 0) over 150k is not exempt.
        self.packages.pop()
        self.packages[2]["dependencies"] = [
            {"name": core, "kind": None, "path": str(self.repo / "crates" / core)}
        ]
        support = "lucidos-support"
        self.package(support)
        self.packages[1]["dependencies"] = [
            {"name": support, "kind": None, "path": str(self.repo / "crates" / support)}
        ]
        self.write(
            "crates/crate-tiers.tsv",
            f"{base}\t-3\n{support}\t-3\n{events}\t0\tengine\n{core}\t2\tengine\n"
            f"{engine}\t4\tengine\n{outside}\t4\n",
        )
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph", failure=f"{support}: new crate exceeds 150000")

        # An untiered oversized new crate fails cleanly instead of raising KeyError.
        self.write(
            "crates/crate-tiers.tsv",
            f"{base}\t-3\n{events}\t0\tengine\n{core}\t2\tengine\n"
            f"{engine}\t4\tengine\n{outside}\t4\n",
        )
        self.run_check("graph", failure=f"missing workspace tiers: {support}")

    def test_wire_leaf_radius_exemption(self):
        api = "lucidos-api"
        root_bin = "lucidos-engine-bin"
        gateway = "lucidos-gateway"
        lower = "lucidos-events"
        self.package(lower, kinds=("test",))
        self.package(api, (lower, None), kinds=("test",))
        self.package(root_bin, (api, None), kinds=("test",))
        self.package(gateway, kinds=("test",))
        self.write(
            "crates/crate-tiers.tsv",
            f"{lower}\t0\tengine\n{gateway}\t4\n{api}\t7\tleaf\n{root_bin}\t8\tengine\n",
        )
        self.write(f"crates/{api}/tests/feature.rs", "\n" * 100_000)
        self.write(f"crates/{gateway}/tests/feature.rs", "\n" * 60_000)
        self.write(f"crates/{root_bin}/tests/feature.rs", "\n" * 10)
        self.write(f"crates/{lower}/tests/feature.rs", "\n" * 10)
        baseline = "crates/crate-graph-baseline.tsv"
        self.write(
            baseline,
            f"depth\t2\n{api}\t{root_bin}\n{root_bin}\t\n{gateway}\t\n{lower}\t{api},{root_bin}\n",
        )
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")
        self.run_check("graph")

        # Pure tier -3 lucidos-wire with zero workspace deps and only leaf,
        # engine-bin, or front-door dependents is exempt from the 150k cap.
        wire = "lucidos-wire"
        self.package(wire)
        wire_edge = {"name": wire, "kind": None, "path": str(self.repo / "crates" / wire)}
        self.packages[1]["dependencies"].append(wire_edge)
        self.packages[3]["dependencies"].append(wire_edge)
        self.write(
            "crates/crate-tiers.tsv",
            f"{wire}\t-3\n{lower}\t0\tengine\n{gateway}\t4\n{api}\t7\tleaf\n{root_bin}\t8\tengine\n",
        )
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph")

        # Adding a lower-tier engine dependent breaks the narrow wire exemption.
        self.packages[0]["dependencies"].append(wire_edge)
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph", failure=f"{wire}: new crate exceeds 150000")
        self.packages[0]["dependencies"].clear()

        # Giving lucidos-wire a workspace dependency also breaks the exemption.
        self.packages[4]["dependencies"].append(
            {"name": lower, "kind": None, "path": str(self.repo / "crates" / lower)}
        )
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph", failure=f"{wire}: new crate exceeds 150000")

    def test_turn_marker_radius_exception_is_bounded(self):
        session, cli, outsider = "lucidos-agent-session", "lucidos-cli", "lucidos-outside"
        root, markers = "lucidos-engine-bin", "lucidos-turn-markers"
        self.package(session, (outsider, None), kinds=("test",))
        self.package(cli, kinds=("test",))
        self.package(root, (session, None))
        self.package(outsider)
        self.write(f"crates/{session}/tests/feature.rs", "\n" * 90_000)
        cli_source = self.write(f"crates/{cli}/tests/feature.rs", "\n" * 70_000)
        tiers = "crates/crate-tiers.tsv"
        old_tiers = f"{session}\t6\tengine\n{cli}\t4\n{root}\t8\tengine\n{outsider}\t-4\n"
        self.write(tiers, old_tiers)
        baseline = "crates/crate-graph-baseline.tsv"
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.git("add", "crates")
        self.git("commit", "-qm", "baseline")

        self.package(markers)
        self.write(tiers, old_tiers + f"{markers}\t-3\n")
        edge = {"name": markers, "kind": None, "path": str(self.repo / "crates" / markers)}
        for consumer in self.packages[:2]:
            consumer["dependencies"].append(edge)
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph")

        cli_source.write_text("\n" * 70_001)
        self.run_check("graph", failure=f"{markers}: new crate exceeds 160000")
        cli_source.write_text("\n" * 70_000)

        self.packages[-1]["dependencies"].append({"name": "any-registry-crate", "kind": None})
        self.run_check("graph", failure=f"{markers}: expected a dependency-free")
        self.packages[-1]["dependencies"].clear()

        newcomer = "lucidos-new-consumer"
        self.package(newcomer, (markers, None))
        self.write(tiers, old_tiers + f"{markers}\t-3\n{newcomer}\t5\n")
        self.write(baseline, self.run_check("graph", "--baseline"))
        self.run_check("graph", failure=f"{markers}: expected a dependency-free")

    def test_coding_agent_variant_branch_guard(self):
        engine = "lucidos-engine"
        leaf = "lucidos-agent-sample"
        self.package(engine)
        self.package(leaf)
        self.write("crates/crate-tiers.tsv", f"{engine}\t2\tengine\n{leaf}\t7\tleaf\n")
        # Holding a CodingAgent value or matching in #[cfg(test)] or in a leaf crate is allowed.
        self.write(
            f"crates/{engine}/src/lib.rs",
            "pub fn default_agent() -> CodingAgent { CodingAgent::ClaudeCode }\n"
            "#[cfg(test)]\nmod tests {\n    fn t(a: CodingAgent) -> bool { a == CodingAgent::Pi }\n}\n",
        )
        self.write(
            f"crates/{leaf}/src/lib.rs",
            "pub fn is_codex(a: CodingAgent) -> bool { a == CodingAgent::Codex }\n",
        )
        self.run_check("tiers")

        # Branching on a CodingAgent variant in engine production code fails the tiers check.
        self.write(
            f"crates/{engine}/src/lib.rs",
            "pub fn bad(a: CodingAgent) -> bool {\n    match a { CodingAgent::Codex => true, _ => false }\n}\n",
        )
        self.run_check("tiers", failure="engine crate branches on CodingAgent variant")

        self.write(
            f"crates/{engine}/src/lib.rs",
            "pub fn bad_eq(a: CodingAgent) -> bool { a == CodingAgent::Pi }\n",
        )
        self.run_check("tiers", failure="engine crate branches on CodingAgent variant")


if __name__ == "__main__":
    unittest.main()
