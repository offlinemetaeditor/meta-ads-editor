#!/usr/bin/env bash
# Claude Code Stop hook. When Rust code changed since the last clean check, the turn
# can only end once these pass:
#   cargo clippy --all-targets -- -D warnings
#   cargo test
# Exit 2 blocks the stop and hands the errors back to Claude to fix.
set -u
cd "${CLAUDE_PROJECT_DIR:-$(dirname "$0")/../..}" || exit 0
input=$(cat)

ok_stamp=target/.rust-gate-ok
last_failure=target/.rust-gate-failure
# Locked files (antivirus scanning a fresh build) are not code problems. Codes, not
# messages: Windows prints those in the system language.
locked='os error 32|os error 5\)|LNK1104|LNK1201'

# Nothing changed since the last clean run.
changed=$(find src tests examples benches build.rs Cargo.toml Cargo.lock -type f \
    \( -name '*.rs' -o -name 'Cargo.toml' -o -name 'Cargo.lock' \) -newer "$ok_stamp" 2>/dev/null | head -n 1)
if [ -f "$ok_stamp" ] && [ -z "$changed" ]; then
    exit 0
fi

out=$(mktemp)
trap 'rm -f "$out"' EXIT

check() {
    cargo clippy --all-targets --quiet -- -D warnings >"$out" 2>&1 || return 1
    cargo test --quiet >>"$out" 2>&1 || return 2
    return 0
}

# Retry a couple of times when files were locked.
for _ in 1 2 3; do
    check
    status=$?
    [ "$status" -eq 0 ] && break
    grep -Eq "$locked" "$out" || break
    sleep 5
done

if [ "$status" -eq 0 ]; then
    mkdir -p target && touch "$ok_stamp" && rm -f "$last_failure"
    exit 0
fi

if grep -Eq "$locked" "$out"; then
    echo '{"systemMessage": "Rust check could not run: build files were locked (antivirus?). Run cargo clippy --all-targets -- -D warnings and cargo test by hand."}'
    exit 0
fi

if [ "$status" -eq 1 ]; then what='cargo clippy --all-targets -- -D warnings'; else what='cargo test'; fi
signature=$(grep -E '^(error|warning)|FAILED|panicked' "$out" | md5sum | cut -d' ' -f1)

# The same failure again after Claude already tried to fix it: stop looping, tell the user.
if printf '%s' "$input" | grep -Eq '"stop_hook_active"[[:space:]]*:[[:space:]]*true' \
    && [ -f "$last_failure" ] && [ "$(cat "$last_failure")" = "$signature" ]; then
    echo "{\"systemMessage\": \"Rust check still failing after a fix attempt ($what). Left for you to look at.\"}"
    exit 0
fi
mkdir -p target && printf '%s' "$signature" >"$last_failure"

{
    echo "Rust check failed: $what"
    echo "Fix the cause. #[expect(..., reason = \"...\")] only when the code is right as it is."
    echo
    tail -n 80 "$out"
} >&2
exit 2
