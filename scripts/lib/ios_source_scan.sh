# shellcheck shell=bash
#
# ios_source_scan.sh: what the iOS shell's Swift may never contain (ADR 0938).
# The shell sends no request of its own and overrides no certificate check, so
# it needs no local network prompt and shows no page iOS would refuse.

# ios_forbidden_uses <file>...: print each forbidden line as path:line:text.
# Exit status: 0 none found, 1 at least one, 2 a file could not be read.
ios_forbidden_uses() {
    local banned='URLSession|NSURLConnection|import[[:space:]]+(Network|CFNetwork)([^[:alnum:]_]|$)'
    banned="$banned|NW(Connection|Browser|Listener|PathMonitor)|SecTrust|serverTrust|URLAuthenticationChallenge"
    grep -nHE "$banned" -- "$@"
    case $? in
        0) return 1 ;;
        1) return 0 ;;
        *) return 2 ;;
    esac
}
