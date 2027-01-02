#!/bin/bash
# shellcheck source=scripts/lib/stale_incremental.sh
source "$(dirname "${BASH_SOURCE[0]}")/stale_incremental.sh"
# shellcheck source=scripts/lib/stale_objects.sh
source "$(dirname "${BASH_SOURCE[0]}")/stale_objects.sh"

STALE_DEPS_STAMP_NAME=.stale-deps-pruned
STALE_DEPS_TRASH_NAME=.stale-deps
STALE_DEP_GROUP_MAX_AGE_SECS=$((14 * 24 * 60 * 60))

# INVARIANT: Remove this selector when stable cargo reclaims unused groups (docs/temporary-measures.md).
# Cargo keeps multiple live hashes per crate in one deps/ dir (multiple semver
# versions in Cargo.lock, check/clippy vs build profiles, host vs target, and
# feature sets). Group by each unit's .fingerprint JSON signature rather than
# crate name, keeping the newest 2 hashes per signature. Fail closed when the
# .fingerprint dir is missing or has no valid unit JSON, or for any hash whose
# unit JSON cannot be read; prune >14d hashes that are orphaned or 3rd+ gen.
_list_stale_dep_groups() (
    local deps="$1" profile="${1%/*}" fp
    fp="$profile/.fingerprint"
    [ -d "$fp" ] || return 0
    perl -MJSON::PP=decode_json -e '
        use strict;
        use warnings;
        my ($deps, $fp, $max_age) = @ARGV;
        my $cutoff = time - $max_age;

        opendir(my $fpdh, $fp) or exit 0;
        my (%fp_exists, %units_by_hash, %hash_unreadable);
        my $valid_jsons = 0;
        while (defined(my $d = readdir $fpdh)) {
            next unless $d =~ /\A(.+)-([0-9a-f]{16})\z/;
            my ($pkg, $hash) = ($1, $2);
            next unless -d "$fp/$d";
            $fp_exists{$hash} = 1;
            opendir(my $udh, "$fp/$d") or do { $hash_unreadable{$hash} = 1; next; };
            while (defined(my $f = readdir $udh)) {
                next unless $f =~ /\.json\z/;
                my @st = lstat "$fp/$d/$f";
                if (!@st || !-f _) { $hash_unreadable{$hash} = 1; next; }
                open(my $fh, "<", "$fp/$d/$f") or do { $hash_unreadable{$hash} = 1; next; };
                local $/;
                my $raw = <$fh>;
                close $fh;
                my $data = eval { decode_json($raw) };
                if (ref($data) ne "HASH"
                    || !defined($data->{rustc})
                    || !defined($data->{path})
                    || !defined($data->{target})
                    || !defined($data->{profile})
                    || !defined($data->{features})
                    || !defined($data->{compile_kind})
                    || ref($data->{rustflags}) ne "ARRAY") {
                    $hash_unreadable{$hash} = 1;
                    next;
                }
                $valid_jsons++;
                my $rf = join("\x1f", map { defined $_ ? "$_" : "" } @{ $data->{rustflags} });
                my $sig = join(
                    "\x1e",
                    $pkg, $f, $data->{path}, $data->{target},
                    $data->{profile}, $data->{features}, $data->{compile_kind}, $rf,
                );
                push @{ $units_by_hash{$hash} }, $sig;
            }
        }
        # Fail closed if no valid fingerprint JSON was found.
        exit 0 unless $valid_jsons > 0;

        opendir(my $ddh, $deps) or die "read deps: $!";
        my (%files_by_hash, %latest_by_hash);
        while (defined(my $file = readdir $ddh)) {
            next unless $file =~ /\A([A-Za-z0-9_][A-Za-z0-9_-]*)-([0-9a-f]{16})(\.[A-Za-z0-9_.-]+)?\z/;
            my $hash = $2;
            my @st = lstat "$deps/$file";
            die "stat $file: $!" unless @st;
            next unless -f _;
            push @{ $files_by_hash{$hash} }, $file;
            $latest_by_hash{$hash} = $st[9]
                if !exists $latest_by_hash{$hash} || $st[9] > $latest_by_hash{$hash};
        }

        my %hashes_by_sig;
        for my $hash (keys %files_by_hash) {
            next if $hash_unreadable{$hash};
            my $sigs = $units_by_hash{$hash} || next;
            for my $sig (@$sigs) {
                $hashes_by_sig{$sig}{$hash} = $latest_by_hash{$hash};
            }
        }

        my %keep_hash;
        for my $sig (keys %hashes_by_sig) {
            my $hmap = $hashes_by_sig{$sig};
            my @sorted = sort { $hmap->{$b} <=> $hmap->{$a} || $b cmp $a } keys %$hmap;
            for my $i (0 .. 1) {
                $keep_hash{ $sorted[$i] } = 1 if $i < @sorted;
            }
        }

        for my $hash (keys %files_by_hash) {
            next if $latest_by_hash{$hash} >= $cutoff;
            next if $hash_unreadable{$hash};
            next if $keep_hash{$hash};
            next if $fp_exists{$hash} && !$units_by_hash{$hash};
            print "$_\n" for @{ $files_by_hash{$hash} };
        }
    ' "$deps" "$fp" "$STALE_DEP_GROUP_MAX_AGE_SECS"
)

_move_stale_deps() (
    local deps="$1" run_trash="$2" work trash
    cargo_build_lock_take 8 "${deps%/*}" 2>/dev/null || return 1
    work="$(mktemp -d "${TMPDIR:-/tmp}/stale-deps.XXXXXXXX")" || return 1
    trap 'rm -rf -- "$work"' EXIT
    _list_stale_dep_groups "$deps" > "$work/groups" || return 1
    list_stale_debug_objects "$deps" "$work" > "$work/generations" || return 1
    sort -u "$work/groups" "$work/generations" > "$work/selected" || return 1
    [ -s "$work/selected" ] || { echo 0; return 0; }
    trash="$(mktemp -d "$run_trash/profile.XXXXXXXX")" || return 1
    perl -e '
        my ($deps, $trash) = @ARGV;
        my ($moved, $failed) = (0, 0);
        while (<STDIN>) {
            chomp;
            if (rename "$deps/$_", "$trash/$_") { ++$moved; }
            else { warn "could not move $_ from $deps: $!\n"; $failed = 1; }
        }
        print "$moved\n";
        exit $failed;
    ' "$deps" "$trash" < "$work/selected"
)

prune_stale_deps_build_dir() {
    local build="$1" stamp run_trash deps moved total=0 deferred=0
    [ -d "$build" ] || return 0
    stamp="$build/$STALE_DEPS_STAMP_NAME"
    [ -z "$(find "$stamp" -mmin "-$STALE_INCREMENTAL_PRUNE_EVERY_MIN" 2>/dev/null)" ] || return 0
    if ! command -v perl >/dev/null 2>&1 || ! perl -MJSON::PP -e 1 >/dev/null 2>&1; then
        echo 'Stale deps: perl with JSON::PP is unavailable; skipped.'
        return 0
    fi
    run_trash="$(mktemp -d "$build/$STALE_DEPS_TRASH_NAME.XXXXXXXX")" || return 1
    while IFS= read -r -d '' deps; do
        [[ "${deps#"$build"/}" == */deps ]] || continue
        if ! moved="$(_move_stale_deps "$deps" "$run_trash")"; then
            deferred=1
        fi
        total=$((total + ${moved:-0}))
    done < <(find "$build" -mindepth 1 -maxdepth 3 -type d \
        \( -name incremental -o -name .fingerprint -o -name build -o -name "$STALE_DEPS_TRASH_NAME.*" \) -prune \
        -o -type d -name deps -print0 -prune)
    (
        rm -rf -- "$run_trash"
        find "$build" -mindepth 1 -maxdepth 1 -type d -name "$STALE_DEPS_TRASH_NAME.*" \
            -mmin "+$STALE_INCREMENTAL_PRUNE_EVERY_MIN" -exec rm -rf -- {} +
    ) </dev/null >/dev/null 2>&1 &
    [ "$deferred" -ne 0 ] || touch "$stamp" || return 1
    if [ "$total" -gt 0 ]; then
        echo "Pruned $total stale files from cargo deps in $build."
    fi
    return 0
}

prune_stale_cargo_builds() {
    local checkout="$1" candidate resolved seen="" path rc=0
    local -a candidates=() unique=()
    local build launch_root launch_build
    build="$(stale_incremental_build_dir "$checkout")" || return 1
    candidates+=("$build" "$checkout/target")
    launch_root="$checkout/target/launch-tree"
    if [ -f "$launch_root/Cargo.toml" ]; then
        launch_build="$(stale_incremental_build_dir "$launch_root" 2>/dev/null || true)"
        [ -z "$launch_build" ] || candidates+=("$launch_build")
        candidates+=("$launch_root/target")
    fi
    for candidate in "${candidates[@]}"; do
        [ -n "$candidate" ] || continue
        resolved="$(cd "$candidate" 2>/dev/null && pwd -P)" || continue
        case "$seen" in
            *"|$resolved|"*) continue ;;
        esac
        seen="${seen}|${resolved}|"
        unique+=("$resolved")
    done
    [ "${#unique[@]}" -gt 0 ] || return 0
    for path in "${unique[@]}"; do
        prune_stale_incremental_at "$path"
        prune_stale_deps_build_dir "$path" || rc=$?
    done
    return "$rc"
}
