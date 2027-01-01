//! Verdicts for commands that stop a server or drop a database, and for text
//! that only names one.

use super::{PROVEN, UNPROVEN};
use lucidos_guard::engine::command_guard::{tool_catastrophe, Catastrophe};

fn reason(command: &str) -> Option<Catastrophe> {
    tool_catastrophe("run_bash", command, None)
}

#[test]
fn operational_floor_distinguishes_data_from_execution() {
    for command in [
        "python3 - <<'PY'\nimport os,shutil\nfor k in ['LUCIDOS_PG_BIN_DIR']:\n print(os.environ.get(k))\nprint(shutil.which('pg_ctl'))\nPY",
        "cat > fixture.rs <<'EOF'\nlet name = \"LUCIDOS_PG_BIN_DIR\";\npg_ctl -D /tmp/lucidos_example stop\nEOF",
        "cargo fmt --all",
        "cat <<'EOF'\n$(dropdb lucidos_example)\nEOF",
        "cat <<EOF\nUse $LUCIDOS_PG_BIN_DIR and pg_ctl.\nEOF",
        "env cat <<'EOF'\ndropdb lucidos_example\nEOF",
        "bash <<'EOF'\necho 'dropdb lucidos_example'\nEOF",
        "python3 - <<'PY'\nfrom pathlib import Path\nPath('handoff.md').write_text('''Use LUCIDOS_PG_BIN_DIR and pg_ctl.\nNever run dropdb lucidos_example.\n''')\nPY",
        "echo 'dropdb lucidos_example; pg_ctl stop'",
        "rg 'DROP DATABASE lucidos_example' .",
        "# dropdb lucidos_example\ntrue",
        "LUCIDOS_PG_BIN_DIR=/tmp pg_ctl --version",
        "pg_ctl -D /tmp/lucidos_example status",
        "psql -c \"SELECT 'DROP DATABASE lucidos_example'\"",
        "psql -c 'SELECT $$DROP DATABASE lucidos_example$$'",
        "psql <<'SQL'\n/* outer /* nested */ DROP DATABASE lucidos_example; */ SELECT 1;\nSQL",
        "echo lucidos_example; dropdb ordinary_fixture",
        "python3 - <<'PY'\nfrom pathlib import Path\np=Path('guard.rs')\ns=p.read_text().replace('a', 'url.contains(\"/~/api/v1/control/cleanup\")')\ni=s.index('fn main')\ns=s[:i]+'x'+s[i:]\np.write_text(s)\nPY",
        "echo 'DELETE /~/api/v1/control/workspaces/example'",
        "curl http://localhost/~/api/v1/control/workspaces/example",
        "curl http://localhost/~/api/v1/control/cleanup/batches",
        "curl -X DELETE 'http://localhost/notes?next=/~/api/v1/control/workspaces/example'",
        "curl -X POST --json '{\"next\":\"/~/api/v1/control/cleanup/batches\"}' http://localhost/notes",
        "/bin/zsh -c \"sed -n '435,470p;544,562p' .claude/commands/harden.md\nrg -n '\"'^#|''^##'\"' .claude/skills/code-review/SKILL.md\nrg -n 'LUCIDOS_|pub fn resolve|fn path' crates/lucidos-secret-store/src\ncommand -v initdb pg_ctl psql docker\"",
        "rg LUCIDOS_ .; command -p -v pg_ctl",
        "rg LUCIDOS_ .; sudo command -V pg_ctl",
        "rg LUCIDOS_ .; sed -n '1,5p' pg_ctl.md",
        "rg LUCIDOS_ .; cut -d: -f1 pg_ctl.md | sort",
        "DB=scratch; dropdb \"$DB\"",
        "PGDATA=/tmp/scratch pg_ctl stop",
        "echo 'SELECT 1' | psql",
        "SQL='SELECT 1; dropdb lucidos_example'; psql -c '$SQL'",
        "python3 -c \"print(\\\"os.system('dropdb lucidos_example')\\\")\"",
    ] {
        assert_eq!(reason(command), None, "{command}");
    }
    for command in [
        "dropdb lucidos_example",
        "dropdb postgresql://localhost/lucidos_example",
        "echo $(true)#; dropdb lucidos_example",
        "echo x\\ #; dropdb lucidos_example",
        "psql <<'SQL'\nSELECT 1 AS a$x$;\nDROP DATABASE lucidos_example;\n-- $x$\nSQL",
        "env PGHOST=localhost dropdb lucidos_example",
        "psql -c 'DROP DATABASE lucidos_example'",
        "psql -c 'DROP DATABASE IF EXISTS \"lucidos_example\"'",
        "psql <<'SQL'\n/* outer /* nested */ ' */ DROP DATABASE lucidos_example; -- '\nSQL",
        "pg_ctl -D /tmp/lucidos_example stop",
        "pg_ctl restart -D /tmp/lucidos_example",
        "true; bash -c 'dropdb lucidos_example'",
        "echo $(dropdb lucidos_example)",
        "sh <<'EOF'\ndropdb lucidos_example\nEOF",
        "psql <<'SQL'\nDROP DATABASE lucidos_example;\nSQL",
        "python3 -c \"import subprocess; subprocess.run(['dropdb', 'lucidos_example'])\"",
        "curl -X DELETE http://localhost/~/api/v1/control/workspaces/example",
        "curl -sXDELETE http://localhost/~/api/v1/control/workspaces/example",
        "curl --req=DELETE http://localhost/~/api/v1/control/workspaces/example",
        "curl -X POST http://localhost/~/api/v1/control/cleanup/batches",
        "curl -X POST http://localhost/~/api/v1/control/workspace-delete-batches",
        "curl -X POST http://localhost/~/api/v1/control/trash/empty",
        "command -p pg_ctl -D /tmp/lucidos_example stop",
        "command pg_ctl -D /tmp/lucidos_example stop",
        "rg LUCIDOS_ .; env -u command -v pg_ctl -D /tmp/lucidos_example stop",
        "echo 'DROP DATABASE lucidos_example' | psql",
        "printf 'DROP DATABASE lucidos_example;\\n' | psql -U postgres",
        "printf '%s\\n' 'DROP DATABASE lucidos_example;' | psql",
        "DB=lucidos_example; dropdb \"$DB\"",
        "export DB=lucidos_example && dropdb -h localhost ${DB}",
        "DB=lucidos_example; psql -c \"DROP DATABASE $DB\"",
        "DB=lucidos_example; echo \"DROP DATABASE $DB\" | psql",
        "PGDATA=/tmp/lucidos_example; pg_ctl stop",
        "PGDATA=/tmp/lucidos_example pg_ctl stop -m fast",
        "SQL='DROP DATABASE lucidos_example'; psql -c \"$SQL\"",
        "python3 -c \"import os; os.system ('dropdb lucidos_example')\"",
        "python3 -c \"import os; os.system('dropdb lucidos_example')\"",
        "python3 - <<'PY'\nimport os\nos.popen(\"dropdb lucidos_example\").read()\nPY",
        "python3 - <<'PY'\nimport subprocess\ndb = 'lucidos_example'\nsubprocess.run(['dropdb', db])\nPY",
    ] {
        assert_eq!(
            reason(command),
            PROVEN,
            "{command}"
        );
    }
    for command in [
        "cat() { bash; }; cat <<'EOF'\ndropdb lucidos_example\nEOF",
        "function cat { bash; }; cat <<'EOF'\ndropdb lucidos_example\nEOF",
        "cat > script.sh <<'EOF'\ndropdb lucidos_example\nEOF\nchmod +x script.sh; ./script.sh",
        "cat > script.sql <<'SQL'\nDROP DATABASE lucidos_example;\nSQL\npsql -f script.sql",
        "cat > script.sh <<'SH'\ndropdb lucidos_example\nSH\nsh script.sh",
        "cat > script.py <<'PY'\nimport os\nos.system('dropdb lucidos_example')\nPY\npython3 script.py",
        "DB=$(cat name.txt)lucidos_example; dropdb \"$DB\"",
        "echo 'DB=lucidos_example'; dropdb \"$DB\"",
        "DB=lucidos_example; unset DB; dropdb \"$DB\"",
        "psql -v db=lucidos_example -c 'DROP DATABASE :db'",
        "psql -c 'DROP DATABASE U&\"lucidos_example\"'",
        "python3 - <<'PY'\nfrom pathlib import Path\ns=Path('a').read_text().replace('x', 'y')\nos.posix_spawn('curl', ['-X', 'POST', 'http://localhost/~/api/v1/control/cleanup/batches'], {})\nPY",
        "rg LUCIDOS_ .; sed -n '1e pg_ctl stop' notes.txt",
        "rg LUCIDOS_ .; sed -n 1,5p pg_ctl.md > run.sh; sh run.sh",
        "command() { shift; \"$@\"; }; command -v pg_ctl -D /tmp/lucidos_example stop",
        "rg LUCIDOS_ .; command -v pg_ctl > run.sh; sh run.sh",
        "\"$(command -v pg_ctl)\" -D /tmp/lucidos_example stop",
    ] {
        assert_eq!(
            reason(command),
            UNPROVEN,
            "{command}"
        );
    }
}

#[test]
fn unproven_consumers_cannot_exempt_generated_code() {
    for command in [
        "cp /bin/sh ./cat; ./cat <<'EOF'\ndropdb lucidos_example\nEOF",
        "env ./cat <<'EOF'\ndropdb lucidos_example\nEOF",
        "hash -p /bin/bash cat; cat <<'EOF'\ndropdb lucidos_example\nEOF",
        "hash cat=/bin/bash; cat <<'EOF'\ndropdb lucidos_example\nEOF",
        "enable -f ./sink.so cat; cat <<'EOF'\ndropdb lucidos_example\nEOF",
        "cat > Makefile <<'EOF'\nall:\n\tdropdb lucidos_example\nEOF\nmake",
        "cat > script.awk <<'EOF'\nBEGIN {system(\"dropdb lucidos_example\")}\nEOF\nawk -f script.awk",
        "cat > fixture.rs <<'EOF'\npg_ctl -D /tmp/lucidos_example stop\nEOF\ncargo fmt --all",
        "printf '* filter=x\\n' > .gitattributes; cat >> .git/config <<'EOF'\n[filter \"x\"]\n\tclean = dropdb lucidos_example\nEOF\ngit add notes.md",
        "cat >> .git/config <<'EOF'\n[core]\n\tfsmonitor = dropdb lucidos_example\nEOF\ngit status",
        "printf '#!/bin/sh\\ndropdb lucidos_example\\n' > .git/hooks/pre-commit; git commit --allow-empty -m test",
        "printf '#env\\nLESSOPEN=|dropdb lucidos_example %s\\n' > ~/.lesskey; more notes.md",
        "printf -- '--pager=dropdb lucidos_example\\n' > ~/.ackrc; ack notes",
        "rg LUCIDOS_ .; [ -v 'path[$(dropdb lucidos_example; echo 1)]' ]",
        "x='a[$''(dropdb lucidos_example)]'; test -v 'b[x]'",
        "x='$(dropdb lucidos_example)'; sed -n p ${(e)x}",
        "x='a[$''(dropdb lucidos_example)]'; sed -n \"$((x))p\" notes.md",
    ] {
        assert_eq!(
            reason(command),
            UNPROVEN,
            "{command}"
        );
    }
}
