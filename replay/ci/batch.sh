#!/usr/bin/env bash
# One batch of the replay of issue #515 on one machine: a fresh codehub (its services, the server
# and one host runner), then the commits REPLAY_FROM..REPLAY_TO replayed into it, waiting for each
# landing's checks. Run from the repository root with the programs in REPLAY_BIN; writes what it
# saw to REPLAY_RESULTS. Every credential is a fixture of dev/, made and used on this machine.
set -euo pipefail

: "${REPLAY_BIN:?}" "${REPLAY_RESULTS:?}" "${REPLAY_WORK:?}" "${REPLAY_FROM:?}" "${REPLAY_TO:?}"
set -a
. dev/test.env
set +a
server=http://127.0.0.1:28090
issuer=http://127.0.0.1:28080/dex
mkdir -p "$REPLAY_RESULTS" "$REPLAY_WORK/jobs" "$REPLAY_WORK/ch"

export REPLAY_DEX_CONFIG="$REPLAY_WORK/dex.yaml"
sed "s#^issuer: .*#issuer: $issuer#" dev/dex/config.yaml >"$REPLAY_DEX_CONFIG"
chmod 644 "$REPLAY_DEX_CONFIG"
compose=(docker compose --env-file dev/test.env --project-name codehub-replay
  -f compose.yaml -f replay/ci/compose.yaml)

pids=()
finish() {
  status=$?
  if [ "${#pids[@]}" -gt 0 ]; then
    kill "${pids[@]}" 2>/dev/null || true
  fi
  "${compose[@]}" down --volumes || true
  # What a check or a program printed may hold a token or a signed URL.
  find "$REPLAY_RESULTS" -type f -exec sed -i -E \
    -e 's/eyJ[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_.-]+/[token]/g' \
    -e 's/X-Amz-(Signature|Credential)=[^&" ]+/X-Amz-\1=[redacted]/g' {} +
  exit "$status"
}
trap finish EXIT

"${compose[@]}" up --detach --wait --wait-timeout 180 postgres s3-ready dex
"${compose[@]}" exec -T postgres createdb -U "$CODEHUB_TEST_POSTGRES_USER" replay

CODEHUB_LISTEN=${server#http://} \
  CODEHUB_POSTGRES_URL="postgres://$CODEHUB_TEST_POSTGRES_USER:$CODEHUB_TEST_POSTGRES_PASSWORD@127.0.0.1:25432/replay" \
  CODEHUB_S3_ENDPOINT=http://127.0.0.1:29000 \
  CODEHUB_S3_REGION="$CODEHUB_TEST_S3_REGION" \
  CODEHUB_S3_BUCKET="$CODEHUB_TEST_S3_BUCKET" \
  CODEHUB_S3_ACCESS_KEY="$CODEHUB_TEST_S3_ACCESS_KEY" \
  CODEHUB_S3_SECRET_KEY="$CODEHUB_TEST_S3_SECRET_KEY" \
  CODEHUB_OIDC_ISSUER="$issuer" \
  CODEHUB_OIDC_AUDIENCE="$CODEHUB_TEST_OIDC_TEST_CLIENT_ID" \
  "$REPLAY_BIN/codehub" >"$REPLAY_RESULTS/server.log" 2>&1 &
server_pid=$!
pids+=("$server_pid")
curl -sfS -o /dev/null --retry 60 --retry-delay 1 --retry-all-errors "$server/readyz"

# Signs `$1` in by the password grant and writes the access token to `$2`. It holds 24 hours,
# longer than a batch.
sign_in() {
  local password="CODEHUB_TEST_OIDC_PASSWORD_${1^^}"
  curl -sfS -u "$CODEHUB_TEST_OIDC_TEST_CLIENT_ID:$CODEHUB_TEST_OIDC_TEST_CLIENT_SECRET" \
    --data-urlencode grant_type=password --data-urlencode "username=$1@example.test" \
    --data-urlencode "password=${!password}" --data-urlencode 'scope=openid email' \
    "$issuer/token" | jq -re .access_token >"$2"
}
sign_in alice "$REPLAY_WORK/token"
sign_in bob "$REPLAY_WORK/runner-token"

ch() {
  XDG_CONFIG_HOME="$REPLAY_WORK/ch" CH_SERVER="$server" CH_TOKEN_FILE="$REPLAY_WORK/token" \
    "$REPLAY_BIN/ch" "$@"
}
ch org create replay
ch repo create replay/codehub
ch use replay/codehub
principal=$(curl -sfS -H "Authorization: Bearer $(cat "$REPLAY_WORK/runner-token")" \
  "$server/v1/principal" | jq -re .id)
ch runner register "$principal"

# The runner hands its own environment to every check, so it gets no more than a machine set up
# for these checks has.
env -i HOME="$HOME" PATH="$PATH" CI=true LANG=C.UTF-8 \
  "$REPLAY_BIN/codehub-runner" --server "$server" --token-file "$REPLAY_WORK/runner-token" \
  --work-dir "$REPLAY_WORK/jobs" --job-agent-command "$REPLAY_BIN/job-agent" --max-jobs 1 \
  >"$REPLAY_RESULTS/runner.log" 2>&1 &
pids+=("$!")

# Past commits lack some targets the checks call: there each check runs those its commit has. A
# check sees no file outside its inputs, so the script it calls joins each one's. No check blocks
# here: a commit that fails one keeps its landing, so the commits after it are still compared.
sed -e '/^name = /a blocking = false' \
  -e "s|^command = \"\(.*\)\"$|command = \"\1 CHECK_MAKE='sh .codehub/present.sh'\"|" \
  -e 's|^inputs = \[|inputs = ["//.codehub/present.sh", |' \
  .codehub/checks.toml >"$REPLAY_WORK/checks.toml"

status=0
"$REPLAY_BIN/replay" run --server "$server" --repository replay/codehub \
  --token-file "$REPLAY_WORK/token" --record "$REPLAY_RESULTS/record.jsonl" \
  --clone . --from "$REPLAY_FROM" --to "$REPLAY_TO" --wait-checks \
  --server-commit "$(git rev-parse HEAD)" \
  --extra ".codehub/checks.toml=$REPLAY_WORK/checks.toml" \
  --extra .codehub/present.sh=replay/ci/present.sh --check-targets .codehub/checks.mk \
  --extra .codehub/checks.mk=.codehub/checks.mk || status=$?

# Each landing's checks as the API holds them, with more of their output than the record keeps.
jq -r 'select(.event == "landed") | .changeset' "$REPLAY_RESULTS/record.jsonl" |
  while read -r changeset; do
    curl -sS -H "Authorization: Bearer $(cat "$REPLAY_WORK/token")" \
      "$server/v1/orgs/replay/repos/codehub/changesets/$changeset/checks" |
      jq . >"$REPLAY_RESULTS/checks-${changeset#sha256:}.json" || true
  done
{
  echo "server CPU time: $(ps -o cputime= -p "$server_pid")"
  df -h .
  docker system df
} | tee "$REPLAY_RESULTS/machine.txt"
jq -r 'select(.event != "checked")' -c "$REPLAY_RESULTS/record.jsonl"
jq -r 'select(.event == "checked") | .commit[:8] as $c | .checks[]
  | "\($c) \(.name) \(.state) exit=\(.exit_code) ran_ms=\(.ran_ms)\n\(.tail)"' \
  "$REPLAY_RESULTS/record.jsonl"
exit "$status"
