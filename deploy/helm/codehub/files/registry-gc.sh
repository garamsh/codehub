# The registry's garbage collection (ADR 0073), run by the registry-gc CronJob: makes the registry
# Deployment read-only, collects, and makes it writable again however the run ends.
# Takes DEPLOYMENT, REGISTRY_BINARY, REGISTRY_CONFIG and ROLLOUT_TIMEOUT.
set -eu

# The whole map: Distribution v3.1.2 ignores REGISTRY_STORAGE_MAINTENANCE_READONLY_ENABLED.
readonly_variable=REGISTRY_STORAGE_MAINTENANCE_READONLY
collection=

writable() {
	status=$?
	trap - EXIT
	if [ -n "$collection" ]; then
		kill "$collection" 2>/dev/null || true
	fi
	# Tried again, as a registry left read-only refuses every push until someone notices.
	for attempt in 1 2 3 4 5; do
		kubectl set env "deployment/$DEPLOYMENT" "$readonly_variable-" && break
		if [ "$attempt" = 5 ]; then
			echo "registry-gc: $DEPLOYMENT is still read-only" >&2
			exit 1
		fi
		sleep "$((attempt * 2))"
	done
	kubectl rollout status "deployment/$DEPLOYMENT" --timeout="$ROLLOUT_TIMEOUT"
	exit "$status"
}
trap writable EXIT
trap 'exit 143' TERM INT

kubectl set env "deployment/$DEPLOYMENT" "$readonly_variable={enabled: true}"
kubectl rollout status "deployment/$DEPLOYMENT" --timeout="$ROLLOUT_TIMEOUT"

# In the background, so that a signal is handled while it runs.
"$REGISTRY_BINARY" garbage-collect --delete-untagged "$REGISTRY_CONFIG" &
collection=$!
wait "$collection"
collection=
