#!/usr/bin/env bash
# Fault runs of the codehub chart in a kind cluster (ADR 0057): builds the cluster, installs
# CloudNativePG, RustFS, Dex and the chart, and runs the five scenarios with the load of
# loadtest/. Each scenario passes where no acknowledged landing is lost and landings succeed
# again within its stated time. The steps are straight-line; every wait is a `kubectl wait`.
#
# Needs kind, kubectl, helm, docker, aws and crane, and the image codehub/server:dev and the loadtest
# and e2e-stack binaries (`make kind-faults-build`); a run also reaches the network (ADR 0057). It
# refuses to start where a cluster of its name exists, and deletes only the one it made.
# KEEP_CLUSTER=1 leaves the cluster up. SCENARIOS lists the ones to run, all five by default.
# BREAK_RESTORED=1 deletes an object from the restored bucket and expects the restore drill to fail
# on it, which is how the drill's own verdict is checked. Each step prints its name and the free
# disk. Where a run fails, the disk, the events, the pods' state and their logs are written
# under kind-faults-evidence/ of the cargo target directory and printed before the cluster goes; a
# file that holds a credential the run made is emptied first, so that none is printed or uploaded.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
cluster=${CLUSTER:-codehub-faults}
work=$(mktemp -d)
target=${CARGO_TARGET_DIR:-$root/target}
loadtest=${LOADTEST:-$target/debug/loadtest}
evidence_dir=$target/kind-faults-evidence
scenarios=${SCENARIOS:-"api-kill failover pooler registry restore"}
cnpg_version=1.30.0
ns=codehub

if kind get clusters 2>/dev/null | grep -qx "$cluster"; then
	echo "a kind cluster named $cluster exists; delete it, or set CLUSTER to another name" >&2
	exit 1
fi
created=
evidence() { # what a failed run leaves to be read: the disk, events, pods, and the logs of every pod
	local namespace pod file
	rm -rf "$evidence_dir"
	mkdir -p "$evidence_dir"
	df -h >"$evidence_dir/df.txt" || true
	kubectl --context "kind-$cluster" get events -A --sort-by=.lastTimestamp >"$evidence_dir/events.txt" 2>&1 || true
	kubectl --context "kind-$cluster" get pods -A -o wide >"$evidence_dir/pods.txt" 2>&1 || true
	kubectl --context "kind-$cluster" describe pods -A >"$evidence_dir/pods-described.txt" 2>&1 || true
	for namespace in "$ns" cnpg-system; do
		for pod in $(kubectl --context "kind-$cluster" -n "$namespace" get pods -o name 2>/dev/null); do
			kubectl --context "kind-$cluster" -n "$namespace" logs "$pod" --all-containers --tail=200 \
				>"$evidence_dir/logs-$namespace-${pod#pod/}.txt" 2>&1 || true
		done
	done
	# The credentials made here, one to a line: the passwords and the lines of the registry's key.
	{
		awk 1 "$work/rustfs-password" "$work/pg-password"
		grep -hv -e '^-----' "$work/keys/registry.pem"
	} 2>/dev/null | grep -v '^$' >"$work/made-credentials" || true
	for file in "$evidence_dir"/*; do
		if [ -s "$work/made-credentials" ] && grep -qF -f "$work/made-credentials" "$file"; then
			echo "withheld: this file held a credential the run made" >"$file"
		fi
		printf '\n--- %s\n' "${file#"$evidence_dir"/}"
		cat "$file"
	done
}
cleanup() {
	local status=$?
	if [ -n "$created" ]; then
		if [ "$status" != 0 ]; then evidence; fi
		if [ "${KEEP_CLUSTER:-}" != 1 ]; then kind delete cluster --name "$cluster" || true; fi
	fi
	rm -rf "$work"
}
trap cleanup EXIT

k() { kubectl --context "kind-$cluster" -n "$ns" "$@"; }
h() { helm --kube-context "kind-$cluster" -n "$ns" "$@"; }
say() { printf '\n== %s (disk: %s free)\n' "$*" "$(df -h --output=avail "$root" | tail -n 1 | tr -d ' ')"; }

# The fixture credentials of the check services; the rest are made here and never printed.
. "$root/dev/test.env"

say "cluster"
created=1
kind create cluster --name "$cluster" --config "$here/kind.yaml" --wait 120s
kubectl --context "kind-$cluster" create namespace "$ns"
kind load docker-image codehub/server:dev --name "$cluster"
node=$(docker inspect --format '{{ .NetworkSettings.Networks.kind.IPAddress }}' "$cluster-control-plane")
s3_endpoint="http://$node:30900"
issuer="http://$node:30556/dex"
server="http://$node:30080"
# crane refuses a token realm that is an address in a private range, so the realm names the node by
# a name that resolves to it (nip.io); the pushes themselves go to the address.
realm="http://${node//./-}.nip.io:30080/v1/registry/token"

say "secrets"
# The passwords, the registry's signing key (ES256, PKCS#8), its id and the JWKS the registry trusts
# it by are made by the check environment's own harness (e2e-stack, which `make e2e` runs the tests
# under).
stack() { (cd "$root" && "$target/debug/e2e-stack" "$@"); }
stack secret "$work/rustfs-password"
stack secret "$work/pg-password"
k create secret generic rustfs-credentials --from-literal=RUSTFS_ACCESS_KEY=codehub --from-file=RUSTFS_SECRET_KEY="$work/rustfs-password"
k create secret generic pg-app-user --type=kubernetes.io/basic-auth --from-literal=username=codehub --from-file=password="$work/pg-password"
pg_password=$(cat "$work/pg-password")
printf 'postgres://codehub:%s@pg-rw:5432/codehub' "$pg_password" >"$work/url-direct"
printf 'postgres://codehub:%s@pg-pooler:5432/codehub' "$pg_password" >"$work/url-pooler"
printf 'postgres://codehub:%s@pg-restored-rw:5432/codehub' "$pg_password" >"$work/url-restored"
k create secret generic pg-url-direct --from-file=url="$work/url-direct"
k create secret generic pg-url-pooler --from-file=url="$work/url-pooler"
k create secret generic pg-url-restored --from-file=url="$work/url-restored"
mkdir "$work/keys"
stack keys "$work/keys"
registry_kid=$(cat "$work/keys/registry.kid")
k create secret generic registry-key --from-file=signing.pem="$work/keys/registry.pem" --from-file=jwks.json="$work/keys/registry-jwks.json"

say "operators and services"
kubectl --context "kind-$cluster" apply --server-side -f "https://github.com/cloudnative-pg/cloudnative-pg/releases/download/v$cnpg_version/cnpg-$cnpg_version.yaml"
kubectl --context "kind-$cluster" -n cnpg-system wait --for=condition=Available deployment/cnpg-controller-manager --timeout=180s
k apply -f "$here/rustfs.yaml"
k rollout status statefulset/rustfs --timeout=300s
k wait --for=condition=Complete job/rustfs-buckets --timeout=300s
sed "s|^issuer:.*|issuer: $issuer|" "$root/dev/dex/config.yaml" >"$work/dex-config.yaml"
k create configmap dex-config --from-file=config.yaml="$work/dex-config.yaml"
k apply -f "$here/dex.yaml"
k wait --for=condition=Available deployment/dex --timeout=120s
k apply -f "$here/postgres.yaml"
k wait --for=condition=Ready cluster/pg --timeout=10m
k wait --for=condition=Available deployment/pg-pooler --timeout=120s

install() { # the chart, with the extra --set arguments given
	h upgrade --install codehub "$root/deploy/helm/codehub" -f "$here/codehub-values.yaml" \
		--set "s3.endpoint=$s3_endpoint" \
		--set "registry.realm=$realm" --set "registry.keyId=$registry_kid" \
		--set "config.CODEHUB_OIDC_ISSUER=$issuer" "$@" --wait --timeout 10m
}

# load LABEL SECONDS [loadtest arguments]: lands under LABEL for SECONDS, in the repository that
# $repository names (LABEL where it is unset), and reads every landing back. The history read back
# derives each changeset's file versions, a row for every path it holds, so one repository for all
# the scenarios made those rows grow with the square of all their landings and filled the runner's
# disk (#601).
load() {
	local label=$1 seconds=$2
	shift 2
	LOADTEST_CLIENT_SECRET=$CODEHUB_TEST_OIDC_TEST_CLIENT_SECRET LOADTEST_PASSWORD=$CODEHUB_TEST_OIDC_PASSWORD_ALICE \
		"$loadtest" --server "$server" --token-url "$issuer/token" --client-id "$CODEHUB_TEST_OIDC_TEST_CLIENT_ID" \
		--scope "openid audience:server:client_id:codehub" --agents 8 --duration "$seconds" \
		--repository "${repository:-$label}" --label "$label" --record "$work/$label.jsonl" "$@"
}
primary() { k get cluster "$1" -o jsonpath='{.status.currentPrimary}'; }

has() { case " $scenarios " in *" $1 "*) return 0 ;; *) return 1 ;; esac; }

say "install"
install --set "postgres.urlSecret.name=pg-url-direct"
load warmup 5

if has api-kill; then
	say "scenario 1: an API pod killed under load"
	load api-kill 60 --fault-after 20 --recover-within 30 \
		--fault "kubectl --context kind-$cluster -n $ns delete \$(kubectl --context kind-$cluster -n $ns get pods -l app.kubernetes.io/component=api -o name | head -n 1) --grace-period=0 --force"
fi

if has failover; then
	say "scenario 2: the PostgreSQL primary killed under load, direct"
	before=$(primary pg)
	load failover 100 --fault-after 20 --recover-within 60 \
		--fault "kubectl --context kind-$cluster -n $ns delete pod $before --grace-period=0 --force"
	k wait --for=condition=Ready cluster/pg --timeout=5m
	after=$(primary pg)
	echo "primary: $before -> $after"
	test "$before" != "$after"
fi

if has pooler; then
	say "scenario 3: the primary killed under load, through the pooler in transaction mode"
	mode=$(k get pooler pg-pooler -o jsonpath='{.spec.pgbouncer.poolMode}')
	echo "pooler mode: $mode"
	test "$mode" = transaction
	install --set "postgres.urlSecret.name=pg-url-pooler"
	before=$(primary pg)
	load pooler 120 --fault-after 20 --recover-within 75 \
		--fault "kubectl --context kind-$cluster -n $ns delete pod $before --grace-period=0 --force"
	k wait --for=condition=Ready cluster/pg --timeout=5m
	after=$(primary pg)
	echo "primary: $before -> $after"
	test "$before" != "$after"
fi

if has registry; then
	say "scenario 4: the registry's pod replaced, its images still pulled from the bucket"
	install --set "postgres.urlSecret.name=pg-url-direct"
	k rollout status deployment/codehub-registry --timeout=120s
	token=$(LOADTEST_CLIENT_SECRET=$CODEHUB_TEST_OIDC_TEST_CLIENT_SECRET LOADTEST_PASSWORD=$CODEHUB_TEST_OIDC_PASSWORD_ALICE \
		"$loadtest" --server "$server" --token-url "$issuer/token" --client-id "$CODEHUB_TEST_OIDC_TEST_CLIENT_ID" \
		--scope "openid audience:server:client_id:codehub" --print-token)
	export DOCKER_CONFIG="$work/docker"
	mkdir -p "$DOCKER_CONFIG"
	printf '%s' "$token" | crane auth login "$node:30500" -u alice --password-stdin --insecure
	base=gcr.io/distroless/static:nonroot@sha256:aafe993665bf6200db38a02c11a9351e782a84b6a45e7f33b6695638c88e3931
	# Each image has a layer of its own, which only the bucket holds once the pod that took the
	# push is gone. The images are under the repository the warmup made.
	for n in $(seq 1 10); do
		mkdir "$work/layer-$n"
		head -c 65536 /dev/urandom >"$work/layer-$n/blob"
		tar -cf "$work/layer-$n.tar" -C "$work/layer-$n" blob
		crane append --insecure -b "$base" -f "$work/layer-$n.tar" -t "$node:30500/acme/warmup/kept-$n:latest" >/dev/null
	done
	before=$(k get pods -l app.kubernetes.io/component=registry -o name)
	k delete pods -l app.kubernetes.io/component=registry --wait=true
	k rollout status deployment/codehub-registry --timeout=120s
	after=$(k get pods -l app.kubernetes.io/component=registry -o name)
	echo "registry pod: $before -> $after"
	test "$before" != "$after"
	for n in $(seq 1 10); do
		crane pull --insecure "$node:30500/acme/warmup/kept-$n:latest" "$work/pulled-$n.tar"
		tar -xOf "$work/pulled-$n.tar" >/dev/null
	done
fi

if has restore; then
	say "scenario 5: restore drill"
	install --set "postgres.urlSecret.name=pg-url-direct"
	repository=restore load before-backup 30
	k apply -f "$here/backup.yaml"
	k wait --for=jsonpath='{.status.phase}'=completed backup/pg-drill --timeout=10m
	export AWS_ACCESS_KEY_ID=codehub AWS_SECRET_ACCESS_KEY=$(cat "$work/rustfs-password") AWS_DEFAULT_REGION=us-east-1
	# The objects are copied after the database backup, so they are a superset of what it refers to.
	aws --endpoint-url "$s3_endpoint" s3 sync s3://codehub s3://codehub-backup --only-show-errors
	repository=restore load after-backup 30
	backup_id=$(k get backup/pg-drill -o jsonpath='{.status.backupId}')
	sed "s/BACKUP_ID/$backup_id/" "$here/postgres-restore.yaml" | k apply -f -
	# The full recovery replays the WAL of every earlier scenario from the bucket; it took 9 minutes in a run, and two replicas follow it.
	k wait --for=condition=Ready cluster/pg-restored --timeout=25m
	aws --endpoint-url "$s3_endpoint" s3 sync s3://codehub-backup s3://codehub-restored --only-show-errors
	install --set "postgres.urlSecret.name=pg-url-restored" --set "postgres.migrateUrlSecret.name=pg-url-restored" \
		--set "s3.bucket=codehub-restored"
	verify() {
		LOADTEST_CLIENT_SECRET=$CODEHUB_TEST_OIDC_TEST_CLIENT_SECRET LOADTEST_PASSWORD=$CODEHUB_TEST_OIDC_PASSWORD_ALICE \
			"$loadtest" --server "$server" --token-url "$issuer/token" --client-id "$CODEHUB_TEST_OIDC_TEST_CLIENT_ID" \
			--scope "openid audience:server:client_id:codehub" "$@"
	}
	if [ "${BREAK_RESTORED:-}" = 1 ]; then
		# A check of the drill: one object of a landing the backup holds is deleted from the restored
		# bucket, and the drill must fail on it even where a missing landing is tolerated.
		say "restored, with one object deleted: the drill must fail"
		digest=$(head -n 1 "$work/before-backup.jsonl" | jq -j .content | sha256sum | cut -d' ' -f1)
		key=$(aws --endpoint-url "$s3_endpoint" s3 ls s3://codehub-restored --recursive | awk -v d="$digest" '$4 ~ d "$" {print $4; exit}')
		test -n "$key"
		aws --endpoint-url "$s3_endpoint" s3 rm "s3://codehub-restored/$key"
		if verify --repository restore --verify "$work/before-backup.jsonl" --tolerate-missing; then
			echo "the drill passed with an object deleted from the restored bucket" >&2
			exit 1
		fi
		echo "the drill failed on the deleted object, as it must"
		exit 0
	fi
	say "restored: what landed before the backup must be there and intact"
	verify --repository restore --verify "$work/before-backup.jsonl"
	say "restored: what landed after it may be absent, but no landing refers to a missing object"
	verify --repository restore --verify "$work/after-backup.jsonl" --tolerate-missing
fi

say "done"
