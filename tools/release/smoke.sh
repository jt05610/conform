#!/bin/sh
# Installs the release in DIST and runs the pizzeria example of the repository REPO with it. With SMOKE_DB set to a
# Postgres, it also serves the app and makes calls with grpcurl.
set -eu
repo=$1 dist=$2
HOME=$(mktemp -d)
export HOME PATH="$HOME/.local/bin:$PATH"
sh "$repo/tools/release/install.sh" --from-dir "$dist"
model=$(mktemp -d)
cp "$repo"/examples/pizzeria/*.proto "$model"
cd "$model"
# A buf.validate rule, whose .proto file comes with the installed program.
awk '{print} /^syntax =/ {print "import \"buf/validate/validate.proto\";"}' "$repo/examples/pizzeria/store.proto" > store.proto
printf '%s\n' 'message ValidateSmoke { string value = 1 [(buf.validate.field).string.min_len = 1]; }' >> store.proto
conform prove pizzeria.proto
conform draw pizzeria.proto net.dot
test -s net.dot
[ -n "${SMOKE_DB:-}" ] || exit 0
conform serve pizzeria.conform --db "$SMOKE_DB" --service kitchen=127.0.0.1:7500 &
server=$!
trap 'kill "$server"' EXIT
call() { grpcurl -plaintext -d "$2" 127.0.0.1:7400 "$1"; }
tries=0
until call shop.Shop/Order '{"customer_id": "ann"}'; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ]
    sleep 1
done
if refusal=$(call shop.Shop/Order '{"customer_id": "ann"}' 2>&1); then echo "A second ann was not refused" >&2; exit 1; fi
printf '%s\n' "$refusal"
printf '%s\n' "$refusal" | grep -q 'Code: AlreadyExists$'
printf '%s\n' "$refusal" | grep -q 'Message: Order: there is a Customer ann already$'
