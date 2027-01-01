# shellcheck shell=bash
# protected_build.sh: the toolchain, caches and environment of a build in a
# source store. Agents can write ~/.cargo, ~/.npmrc and ~/.gitconfig, so such a
# build reads none of them.
#
# An owner launch copies the pinned Rust toolchain into the store. A later build
# that needs another version fails and asks for a relaunch.
#
# Sourced by source_store.sh. Targets bash 3.2. Tested by protected_build_test.sh.

PROTECTED_BUILD_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Only an administrator can write these.
PROTECTED_SYSTEM_PATH="/usr/bin:/bin:/usr/sbin:/sbin"

_pinned_rust_channel() { # <tree>
    local channel
    channel="$(sed -n 's/^channel = "\([A-Za-z0-9._-]*\)"$/\1/p' "$1/rust-toolchain.toml")" || return 1
    case "$channel" in
        "" | .*)
            echo "ERROR: $1/rust-toolchain.toml names no Rust version" >&2
            return 1
            ;;
    esac
    echo "$channel"
}

protected_toolchain_dir() { # <store> <tree>
    local channel
    channel="$(_pinned_rust_channel "$2")" || return 1
    echo "$1/toolchain/$channel"
}

_copy_folder() { # <from> <to>
    if [ "$(uname -s)" = Darwin ]; then
        cp -ac "$1" "$2"
    else
        cp -a --reflink=auto "$1" "$2"
    fi
}

# Put the Rust toolchain that <tree> pins into <store>. Only a launch that the
# owner typed calls this, since it trusts what rustup has on disk.
provision_protected_toolchain() { # <store> <tree>
    local dest sysroot staged
    dest="$(protected_toolchain_dir "$1" "$2")" || return 1
    [ ! -x "$dest/bin/cargo" ] || return 0
    sysroot="$(cd "$2" && unset RUSTUP_TOOLCHAIN && rustc --print sysroot)" || return 1
    if [ ! -x "$sysroot/bin/cargo" ] || [ ! -x "$sysroot/bin/rustc" ]; then
        echo "ERROR: $sysroot holds no Rust toolchain" >&2
        return 1
    fi
    mkdir -p "$1/toolchain" || return 1
    staged="$1/toolchain/.new.$$"
    rm -rf "$staged"
    case "$sysroot" in
        # A distribution's Rust shares its folder with every other program.
        /usr | /usr/local) ln -s "$sysroot" "$staged" || return 1 ;;
        *)
            echo "Copying the Rust toolchain into the protected builds..." >&2
            _copy_folder "$sysroot" "$staged" || {
                rm -rf "$staged"
                return 1
            }
            ;;
    esac
    # A rename onto a folder that another launch finished fails, and theirs stays.
    perl -e 'rename($ARGV[0], $ARGV[1]) or exit 1' "$staged" "$dest" || rm -rf "$staged"
    [ -x "$dest/bin/cargo" ]
}

# Remove the toolchains that <tree> no longer pins. The caller holds tree.lock.
prune_protected_toolchains() { # <store> <tree>
    local kept old
    kept="$(protected_toolchain_dir "$1" "$2")" || return 1
    for old in "$1"/toolchain/*; do
        [ "$old" = "$kept" ] || rm -rf "$old"
    done
}

# Whether PATH has npm and a `node` that runs the Vite <tree> locks.
_node_fits() { # <tree>
    command -v npm >/dev/null && node -e '
        const lock = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
        const have = process.versions.node.split(".").map(Number);
        const fits = lock.packages["node_modules/vite"].engines.node.split("||").some((part) => {
            const match = /^\s*(\^|>=)(\d+)\.(\d+)\.(\d+)\s*$/.exec(part);
            if (!match) return false;
            const want = match.slice(2).map(Number);
            const at = have.findIndex((n, i) => n !== want[i]);
            const newer = at === -1 || have[at] > want[at];
            return newer && (match[1] === ">=" || have[0] === want[0]);
        });
        process.exit(fits ? 0 : 1);
    ' "$1/package-lock.json" 2>/dev/null
}

# Name the owner's Node in <bin> when the system has none that fits.
_choose_node() { # <bin> <tree>
    local tool found
    if PATH="$PROTECTED_SYSTEM_PATH" _node_fits "$2"; then
        rm -f "$1/node" "$1/npm" "$1/npx"
        return 0
    fi
    for tool in node npm npx; do
        found="$(command -v "$tool")" || continue
        case "$found" in "$1"/*) continue ;; esac
        # A rename, since another build may be starting this name right now.
        ln -s "$found" "$1/.$tool.$$" && mv -f "$1/.$tool.$$" "$1/$tool" || return 1
    done
}

# Set this shell's environment for a build in <store>. Run it in a subshell, or
# in a script that only builds.
# INVARIANT: No engine or gateway starts with this environment, since agents
# inherit theirs.
protected_build_env() { # <store> <tree>
    local caches="$1/caches" toolchain name
    toolchain="$(protected_toolchain_dir "$1" "$2")" || return 1
    mkdir -p "$caches/bin" "$caches/home" "$caches/cargo" "$caches/npm" || return 1
    for name in $(compgen -e); do
        case "$name" in
            CARGO_BUILD_JOBS) ;; # the build slot sets it
            CARGO | CARGO_* | RUSTC | RUSTC_* | RUSTDOC | RUSTDOCFLAGS | RUSTFLAGS | RUSTUP_* | \
                SCCACHE_* | npm_config_* | NPM_CONFIG_* | NODE_OPTIONS | NODE_PATH | GIT_*)
                unset "$name"
                ;;
        esac
    done
    _choose_node "$caches/bin" "$2" || return 1
    # npm refuses one file as both of its configs.
    : >>"$caches/npmrc" && : >>"$caches/npmrc-global" || return 1
    export LUCIDOS_PROTECTED_CARGO="$toolchain/bin/cargo" LUCIDOS_PROTECTED_HOME="$caches/home"
    export CARGO_HOME="$caches/cargo" RUSTC="$toolchain/bin/rustc" RUSTDOC="$toolchain/bin/rustdoc"
    # Empty turns off the sccache that .cargo/config.toml names. Its client trusts
    # whatever listens on a local port.
    export RUSTC_WRAPPER=""
    export NPM_CONFIG_USERCONFIG="$caches/npmrc" NPM_CONFIG_GLOBALCONFIG="$caches/npmrc-global"
    export NPM_CONFIG_CACHE="$caches/npm"
    export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
    export PATH="$PROTECTED_BUILD_LIB_DIR/protected-bin:$toolchain/bin:$caches/bin:$PROTECTED_SYSTEM_PATH:$PATH"
}
