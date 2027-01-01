#!/usr/bin/env bash
# Insert before the first top-level test module to preserve production spans
# where tests follow production code, and satisfy clippy's
# items_after_test_module. With no test module, append. The shift count
# includes test code and excludes blank lines and line comments. A named module
# must exist so a benchmark cannot silently switch anchors.
measure_probe() ( # <file> <sequence> [test-module]
    local file="$1" sequence="$2" module="${3:-}" scratch
    scratch="$(mktemp "$file.probe.XXXXXX")" || return
    trap 'rm -f "$scratch"' EXIT
    local report
    report="$(awk -v n="$sequence" -v output="$scratch" -v module="$module" '
        function emit() {
            printf "#[allow(dead_code)]\nfn measure_engine_build_probe_%s() -> u32 {\n    %s\n}\n\n", n, n > output
        }
        {
            lines[NR] = $0
            if (anchor) next
            ends_attribute = /\][[:space:]]*(\/\/.*)?$/
            if (/^#\[/ || /^\/\/\//) {
                if (!attributes) attributes = NR
                if (/^#\[cfg\(test\)\][[:space:]]*(\/\/.*)?$/) test = 1
                multiline = /^#\[/ && !ends_attribute
                next
            }
            if (multiline) {
                if (ends_attribute) multiline = 0
                next
            }
            if (test && /^(pub(\([^)]*\))?[[:space:]]+)?mod[[:space:]]+/) {
                name = $0
                sub(/^(pub(\([^)]*\))?[[:space:]]+)?mod[[:space:]]+/, "", name)
                sub(/[[:space:];{].*$/, "", name)
                if (module == "" || name == module) anchor = attributes
            }
            if (!/^[[:space:]]*($|\/\/)/) attributes = test = 0
        }
        END {
            if (module != "" && !anchor) exit 2
            for (i = 1; i <= NR; i++) {
                if (i == anchor) emit()
                print lines[i] > output
                if (anchor && i >= anchor && lines[i] !~ /^[[:space:]]*($|\/\/)/)
                    shifted++
            }
            if (!anchor) {
                print "" > output
                anchor = NR + 2
                emit()
            }
            if (close(output) != 0) exit 1
            printf "line %d, %d code lines shifted", anchor, shifted
        }
    ' "$file")" || {
        printf 'Could not insert probe in %s (test module: %s)\n' "$file" "${module:-any}" >&2
        return 1
    }
    mv "$scratch" "$file" || return
    printf 'probe %s: %s\n' "$file" "$report"
)

# The order the gateway probes run in. Change it whenever that order changes,
# so a comparison refuses a baseline measured in the old order.
MEASURE_PROBE_ORDER=by-mode

# Fail unless every row of each gateway results file records the current
# probe order. Results rows: <step> <seconds> <jobs> <rss KiB> <host rss>
# <rustc rss KiB> <samples> <probe order>.
measure_probe_order_check() { # <results>...
    awk -F '\t' -v order="$MEASURE_PROBE_ORDER" '
        $8 != order {
            printf "not comparable: %s step %s records probe order %s, not %s\n", FILENAME, $1, ($8 == "" ? "none" : $8), order
            failed = 1
        }
        END { exit failed }
    ' "$@"
}

# Fail on a missing row, a missing sample, a job count mismatch or a missed
# limit. Rows as for measure_probe_order_check, which runs first.
measure_gate() { # <baseline results> <current results> <limits> <samples>
    awk -F '\t' -v samples="$4" '
        FILENAME == ARGV[1] { base[$1] = $0; next }
        FILENAME == ARGV[2] { cur[$1] = $0; next }
        /^#/ || NF == 0 { next }
        {
            step = $1; rows++
            if (!(step in base) || !(step in cur)) { print "gate: missing row " step; failed = 1; next }
            split(base[step], b, "\t"); split(cur[step], c, "\t")
            if (b[7] != samples || c[7] != samples) { print "gate: missing sample in " step; failed = 1; next }
            if (b[3] != c[3]) { print "gate: " step " ran with " b[3] " and " c[3] " jobs"; failed = 1; next }
            if (!(b[2] > 0)) { print "gate: missing wall time in " step; failed = 1; next }
            wall = c[2] / b[2]
            if (wall > $2) { printf "gate: %s wall %.2fx exceeds %sx\n", step, wall, $2; failed = 1 }
            if ($3 != "-") {
                # A zero RSS means no rustc row was recorded, not a free build.
                if (b[6] !~ /^[1-9][0-9]*$/ || c[6] !~ /^[1-9][0-9]*$/) { print "gate: missing RSS in " step; failed = 1 }
                else if ((rss = c[6] / b[6]) > $3) { printf "gate: %s RSS %.2fx exceeds %sx\n", step, rss, $3; failed = 1 }
            }
        }
        END {
            if (!rows) { print "gate: no limits"; failed = 1 }
            exit failed
        }
    ' "$1" "$2" "$3"
}
