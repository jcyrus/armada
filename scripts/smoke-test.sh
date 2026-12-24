#!/bin/sh
# Checks that a built Armada runs, away from the machine's own settings.
#
#   scripts/smoke-test.sh path/to/directory-with-both-binaries 0.1.0
set -eu

usage="usage: scripts/smoke-test.sh <directory> <version>"
dir=$(cd "${1:?$usage}" && pwd)
version=${2:?$usage}

HOME=$(mktemp -d)
export HOME
trap 'rm -rf "$HOME"' EXIT

reported=$("$dir/armada" --version)
if [ "$reported" != "armada $version" ]; then
    echo "expected version $version, but the binary says: $reported" >&2
    exit 1
fi
"$dir/armada" --help > /dev/null
"$dir/armada" config init
"$dir/armada" config
"$dir/armada" rules > /dev/null

# The hooks have to name the shim that came along, and it must never hold an
# agent up: with no cockpit there, it says nothing and succeeds.
mkdir "$HOME/.claude"
"$dir/armada" hooks install claude
grep -q "$dir/armada-hook" "$HOME/.claude/settings.json"
said=$(echo '{"hook_event_name":"Stop"}' | "$dir/armada-hook" "$HOME/nobody.sock")
test -z "$said"
echo "ok"
