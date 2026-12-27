# The test credentials, read once here and exported to every recipe and to the compose commands.
include dev/test.env
export

# Extra arguments for cargo nextest run in `test` and `e2e`: a filter, for instance.
TEST_ARGS ?=

# Every cargo command below selects the whole workspace, so they all resolve one feature set and
# reuse what `build` compiled; a narrower selection (`-p`, `--exclude`) resolves other features and
# compiles the shared crates again. The nextest profiles in .config/nextest.toml choose which tests
# a run starts, and the binaries `build` produced are run from this directory rather than through
# `cargo run -p`. Exported, as every variable here is, so cargo and nextest build into it too.
CARGO_TARGET_DIR ?= $(CURDIR)/target
BIN := $(CARGO_TARGET_DIR)/debug

.PHONY: lint format test without-garam web e2e e2e-web e2e-garam test-pg-modes loadtest loadtest-smoke loadtest-rate build images ci mutants services services-down

lint:
	CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets --locked

format:
	cargo fmt --all --check

# SHARD=<n>/<m> runs the n-th of m parts of the workspace tests (nextest's slice partition), and the
# doc tests go with the first part; empty, the whole set runs.
SHARD ?=

# PACKAGES narrows `test` to those packages and every package that depends on them; empty, every
# package is tested.
PACKAGES ?=
TEST_FILTER = $(if $(strip $(PACKAGES)),-E '$(subst $(SPACE), | ,$(foreach p,$(PACKAGES),rdeps($(p))))')

# Starts the check services (compose.yaml) and runs the workspace tests, without the e2e
# package (the default nextest profile leaves it out), with the CODEHUB_TEST_* variables of
# dev/test.env. A run that selects no test fails. The services stay up afterwards;
# `make services-down` stops them.
test: services
	cargo nextest run --workspace --locked --no-tests=fail $(if $(SHARD),--partition slice:$(SHARD)) $(TEST_FILTER) $(TEST_ARGS)
ifeq ($(filter-out 1/%,$(SHARD)),)
	cargo test --doc --workspace --locked
endif

# How many tests the last run of `test` ran, read from the report nextest writes (.config/nextest.toml),
# and how many it lists without a partition; `shards-add-up` fails unless the COUNTS of the shards add
# up to LISTED.
.PHONY: test-count test-listed shards-add-up
test-count:
	@grep -o -m1 'tests="[0-9]*"' "$(CARGO_TARGET_DIR)/nextest/default/junit.xml" | tr -dc '0-9\n'

test-listed:
	@cargo nextest list --workspace --locked --message-format json $(TEST_FILTER) | jq '[."rust-suites"[].testcases[] | select(."filter-match".status == "matches")] | length'

shards-add-up:
ifeq ($(filter test,$(CI_TARGETS)),)
	@echo "shards-add-up: no test was asked for"
else
	ran=0; for count in $(COUNTS); do ran=$$((ran + count)); done; \
	echo "shards-add-up: the shards ran $$ran tests ($(COUNTS)); nextest lists $(LISTED)"; \
	test "$$ran" -eq "$(LISTED)"
endif

# Builds the workspace without its default features, which only codehub's garam feature is
# (ADR 0106), warnings denied, and runs codehub's own unit tests, among them the one that the grn
# profile and the garam changes are refused there. The workspace stays selected, so the other
# crates are the ones the test target built.
without-garam:
	CARGO_BUILD_WARNINGS=deny cargo nextest run --workspace --no-default-features --locked --no-tests=fail -E 'package(codehub) and kind(lib)'

# The app of web/ (ADR 0127), on the Node line web/.node-version names: installs the packages
# package-lock.json pins, checks their format and lint (Biome, which counts the files it checked)
# and their types, runs the unit tests (Vitest, which fails where it finds none) and builds the app
# into web/dist, which the web role serves.
web:
	cd web && npm ci && npm run format && npm run types && npm test && npm run build

# The compose and environment files the e2e stacks and tests name.
CODEHUB_E2E_COMPOSE := $(CURDIR)/compose.yaml
CODEHUB_E2E_COMPOSE_ENV := $(CURDIR)/dev/test.env
CODEHUB_PG_MODES_COMPOSE := $(CODEHUB_E2E_COMPOSE)
CODEHUB_PG_MODES_ENV := $(CODEHUB_E2E_COMPOSE_ENV)
CODEHUB_GARAM_E2E_COMPOSE := $(CURDIR)/compose.garam.yaml

# The stacks of the e2e targets come up and go down around their tests through the harness
# e2e-stack (e2e/src/main.rs), which `build` produced: it writes a stack's throwaway keys, brings
# the stack up with `docker compose up --wait`, runs the tests, and takes the stack and the keys
# down at every exit, the tests' failure and an interrupt included.
E2E_STACK := "$(BIN)/e2e-stack"

# Runs the e2e package (the nextest profile e2e), against the same services and variables as `test`,
# on the binaries `build` produced. The registry tests (names containing registry_) need zot
# (ADR 0097), whose image is public: the harness adds the registry, a profile of compose.yaml, to
# the running check services without recreating them, and removes it afterwards; what it stored
# under `oci/` of the bucket stays in the store, which `services-down` removes. Name them in
# TEST_ARGS to run only them, as `make e2e TEST_ARGS=registry_`.
e2e: export CODEHUB_REGISTRY_E2E_DIR := $(CARGO_TARGET_DIR)/registry-e2e
e2e: build services
	$(E2E_STACK) registry -- cargo nextest run --workspace --profile e2e --locked --no-tests=fail -E 'not test(garam_) and not test(pg_modes_) and not binary_id(e2e::web)' $(TEST_ARGS)

# The browser tests (e2e/tests/web.rs): the built codehub as the API and the web role against the
# check services' Dex, serving the app `web` built, and the tests of web/e2e run by Playwright in
# its Chromium, which it installs first. `e2e` leaves them out.
e2e-web: build services web
	cd web && npx playwright install chromium
	cargo nextest run --workspace --profile e2e --locked --no-tests=fail -E 'binary_id(e2e::web)'

# The e2e tests whose names contain garam_ run against garam's published images, compose.garam.yaml,
# which the garam-e2e workflow alone may pull, so `e2e` skips them and this target runs them as a
# project of their own, through the harness. Needs the images in the local Docker image store; it is
# not part of `ci`.
e2e-garam: export CODEHUB_GARAM_E2E_DIR := $(CARGO_TARGET_DIR)/garam-e2e
e2e-garam: export CODEHUB_GARAM_E2E_CA := $(CARGO_TARGET_DIR)/garam-e2e/ca.crt
e2e-garam: export CODEHUB_GARAM_E2E_USER := $(shell id -u):$(shell id -g)
e2e-garam: build services
	$(E2E_STACK) garam -- cargo nextest run --workspace --profile e2e --locked --no-tests=fail -E 'binary_id(e2e::garam)'

# The tests whose names begin pg_modes_ run against the profile pg-modes of compose.yaml (ADR 0054):
# a primary, a standby and PgBouncer, as a project of its own, through the harness, so the check
# services stay up. The failover test stops the primary, so it runs after the others, which share
# it.
test-pg-modes: build services
	$(E2E_STACK) pg-modes -- sh -c "\
		cargo nextest run --workspace --profile e2e --locked --no-tests=fail -E 'binary_id(e2e::pg_modes) and not test(pg_modes_failover)' && \
		cargo nextest run --workspace --profile e2e --locked --no-tests=fail -E 'binary_id(e2e::pg_modes) and test(pg_modes_failover)'"

# `loadtest-smoke` runs binaries alone, so a job that runs nothing else builds them with
# LOADTEST_BUILD=bins, which leaves the test binaries out.
LOADTEST_BUILD ?= build

# The load harness against two codehub replicas and the check services: a smoke run of every
# scenario in the debug build, which fails on an unexpected status or a replica that dies;
# landing-rate measures two delays on one seed and writes a file for each. The loadtest and codehub
# binaries are the ones `build` produced.
loadtest-smoke: $(LOADTEST_BUILD) services
	"$(BIN)/loadtest" --scenario all --agents 4 --duration 5
	rm -f "$(CARGO_TARGET_DIR)"/loadtest-smoke-rate-*.json
	"$(BIN)/loadtest" --scenario landing-rate --files 200 --rate 5 --duration 5 --database-delay-ms 0,1 --json "$(CARGO_TARGET_DIR)/loadtest-smoke-rate.json" --logs "$(CARGO_TARGET_DIR)/loadtest-smoke-logs"
	test -f "$(CARGO_TARGET_DIR)/loadtest-smoke-rate-5-0.json"
	test -f "$(CARGO_TARGET_DIR)/loadtest-smoke-rate-5-1.json"
	test -s "$(CARGO_TARGET_DIR)/loadtest-smoke-logs/landing-rate-replica-0.log"

# The full run for the scale baseline: release binaries, 200 agents, LOADTEST_DURATION seconds per
# scenario; the figures are also written to target/loadtest.json.
LOADTEST_DURATION ?= 60

loadtest: services
	cargo build --locked --release -p codehub -p loadtest
	cargo run --locked --release -p loadtest -- --scenario all --agents 200 --duration $(LOADTEST_DURATION) --json target/loadtest.json

# The scenario landing-rate in the release build: LOADTEST_RATE landings a second for
# LOADTEST_DURATION seconds against a repository of LOADTEST_FILES files, with LOADTEST_DELAY_MS
# added to each round trip to the database; the figures are also written to
# target/loadtest-rate-<files>-<rate>-<delay>.json, and the replicas' logs and metrics to
# target/loadtest-rate-<files>-logs/. LOADTEST_RATE and LOADTEST_DELAY_MS take
# comma-separated lists: the repository is seeded once and each rate is measured at each delay.
LOADTEST_FILES ?= 10000
LOADTEST_RATE ?= 3.5
LOADTEST_DELAY_MS ?= 0

loadtest-rate: services
	cargo build --locked --release -p codehub -p loadtest
	cargo run --locked --release -p loadtest -- --scenario landing-rate --files $(LOADTEST_FILES) --rate $(LOADTEST_RATE) --database-delay-ms $(LOADTEST_DELAY_MS) --duration $(LOADTEST_DURATION) --json target/loadtest-rate-$(LOADTEST_FILES).json --logs target/loadtest-rate-$(LOADTEST_FILES)-logs

build:
	cargo build --workspace --all-targets --locked

.PHONY: bins
bins:
	cargo build --workspace --locked

# Builds the images IMAGES names (deploy/), all three by default, then runs each image's binary with
# --help and checks that the image's user is not root. The ch image holds no libc, so its --help runs, of ch
# and of actions-to-checks beside it, also fail where a binary is not statically linked. IMAGE_VERSION and IMAGE_REVISION are the
# image's version and revision labels.
IMAGES ?= server runner ch
IMAGE_VERSION ?= dev
IMAGE_REVISION ?= $(shell git rev-parse HEAD)

images:
	set -eu; \
	for name in $(IMAGES); do \
		image=codehub/$$name:$(IMAGE_VERSION); \
		docker build -f deploy/$$name.Dockerfile \
			--build-arg IMAGE_VERSION=$(IMAGE_VERSION) --build-arg IMAGE_REVISION=$(IMAGE_REVISION) \
			-t $$image .; \
		docker run --rm $$image --help; \
		if test $$name = ch; then docker run --rm --entrypoint /usr/local/bin/actions-to-checks $$image --help; fi; \
		configured=$$(docker image inspect --format '{{.Config.User}}' $$image); \
		user=$${configured%%:*}; \
		size=$$(docker image inspect --format '{{.Size}}' $$image); \
		echo "images: $$image runs as user $$configured, $$size bytes"; \
		test -n "$$user"; \
		test "$$user" != 0; \
		test "$$user" != root; \
	done

# Fails where an image of IMAGES is not among RAN, the images the jobs of the images workflow built.
.PHONY: images-covered
images-covered:
	@echo "images-covered: make images builds $(words $(IMAGES)) images ($(IMAGES)); the jobs built: $(RAN)"
	@test -z "$(strip $(filter-out $(RAN),$(IMAGES)))" || { echo "images-covered: no job built: $(filter-out $(RAN),$(IMAGES))"; exit 1; }

# The one list of what `ci` runs. The ci workflow runs these targets in jobs that run at once, and
# `ci-covered` fails where one of them is in none of RAN, the targets those jobs ran.
CI_COMPILE := lint format build
CI_TARGETS := $(CI_COMPILE) helm-check web test without-garam e2e e2e-web test-pg-modes loadtest-smoke

.PHONY: ci-covered
ci-covered:
	@echo "ci-covered: make ci runs $(words $(CI_TARGETS)) targets ($(CI_TARGETS)); the jobs ran: $(RAN)"
	@test -z "$(strip $(filter-out $(RAN),$(CI_TARGETS)))" || { echo "ci-covered: no job ran: $(filter-out $(RAN),$(CI_TARGETS))"; exit 1; }

# The check services start while lint, format and build run: pulling their images and waiting for
# them to be healthy takes as long as those three together and needs no compile, and the tests after
# them need the services up. The three run one after another, in that order, in their own recipe.
ci:
	$(MAKE) -j2 services ci-compile
	$(MAKE) $(filter-out $(CI_COMPILE),$(CI_TARGETS))

# Lints the chart (deploy/helm/codehub), renders it for each set of values in its ci/ directory and
# reports how many sets and objects (a set that renders no object fails), then asserts what the
# garam values render: the routes, the key mounts, the registry and what the chart refuses
# (crates/codehub/tests/chart.rs). The run fails where it selects no test.
.PHONY: helm-check
helm-check:
	set -eu; \
	cases=0; objects=0; \
	for values in deploy/helm/codehub/ci/*.yaml; do \
		helm lint --strict deploy/helm/codehub -f $$values; \
		count=$$(helm template codehub deploy/helm/codehub -f $$values | grep -c '^kind:'); \
		test "$$count" -gt 0; \
		cases=$$((cases + 1)); objects=$$((objects + count)); \
	done; \
	echo "helm-check: $$cases sets of values linted and rendered, $$objects objects"; \
	test "$$cases" -gt 0
	cargo nextest run --workspace --locked --no-tests=fail -E 'binary_id(codehub::chart)'

# The fault runs of the chart in a kind cluster (deploy/helm/tests, ADR 0057). Not part of `ci`: it
# takes long and needs kind; the kind-faults workflow runs it on demand. kind-faults-build makes what
# the run needs, the server image and the loadtest and e2e-stack binaries, and kind-faults-run runs it,
# so that the workflow can drop the Docker build cache between the two.
.PHONY: kind-faults kind-faults-build kind-faults-run
kind-faults:
	$(MAKE) kind-faults-build
	$(MAKE) kind-faults-run

kind-faults-build:
	$(MAKE) images IMAGES=server
	cargo build --locked -p loadtest -p e2e --bins

kind-faults-run:
	deploy/helm/tests/kind-faults.sh

.PHONY: ci-compile
ci-compile:
	set -e; for target in $(CI_COMPILE); do $(MAKE) $$target; done

# A fast local check, not the gate: `ci` stays the whole set. It lints the workspace, which only
# re-lints the packages changed since the last run and their dependents, and runs the tests of the
# packages that differ from origin/main (committed, staged, unstaged and untracked files) and of
# every package that depends on them. A change to a workspace-wide file runs every test. The e2e
# package (left out by the default nextest profile) and the doc tests are left to `ci`.
# The files that differ from CHANGED_BASE, untracked ones included. A moved file counts at both
# paths (--no-renames), so a move cannot hide where it came from.
CHANGED_BASE ?= origin/main
CHANGED_FILES := $(shell { git diff --no-renames --name-only $(CHANGED_BASE); git ls-files --others --exclude-standard; } | sort -u)
# The packages a changed file belongs to, and those whose tests read it from outside: the chart and
# the deployment guide are held by tests of codehub, and the guide by codehub-runner's too.
CHANGED_PACKAGES := $(shell printf '%s\n' $(CHANGED_FILES) | sed -n -e 's|^crates/\([^/]*\)/.*|\1|p' -e 's|^\(loadtest\)/.*|\1|p' -e 's|^\(replay\)/.*|\1|p' \
	-e 's|^deploy/helm/.*|codehub|p' -e 's|^docs/guide/deployment\.md$$|codehub\ncodehub-runner|p' | sort -u)
CHANGED_WIDE := $(filter Cargo.toml Cargo.lock clippy.toml rust-toolchain.toml Makefile .config/% dev/test.env,$(CHANGED_FILES))
EMPTY :=
SPACE := $(EMPTY) $(EMPTY)
COMMA := ,

.PHONY: check-changed
check-changed: lint services
ifneq ($(CHANGED_WIDE),)
	@echo "check-changed: workspace-wide change ($(CHANGED_WIDE)); running every test"
	cargo nextest run --workspace --locked --no-tests=fail $(TEST_ARGS)
else ifneq ($(CHANGED_PACKAGES),)
	@echo "check-changed: packages changed against origin/main: $(CHANGED_PACKAGES); testing them and their dependents"
	cargo nextest run --workspace --locked --no-tests=fail -E '$(subst $(SPACE), | ,$(foreach p,$(CHANGED_PACKAGES),rdeps($(p))))' $(TEST_ARGS)
else
	@echo "check-changed: no package changed against origin/main; no test selected"
endif

# Which checks a pull request owes before it merges (docs/convention/ci.md, "What runs before and
# after a merge"), and the one list of paths that decides it. A changed file is named by the first
# rule below that matches it. The set is `whole` where any file is named by a WHOLE_ rule or by
# none, where no file changed, on every event but a pull request, and where FULL_CHECKS is true
# (the label full-checks). Otherwise it is `changed`: format, lint, `web` for PART_WEB, `helm-check`
# for PART_CHART and the tests of the changed packages and their dependents; the rest of CI_TARGETS,
# the images and garam-e2e are left to the run on main. A path joins a PART_ rule only where what it
# can break is caught by those or can wait for that run.
#
# A WHOLE_ rule is one of five reasons. A path of the app, the server, the database or ch that is in
# none of them is named by a PART_ rule; a new path no rule names gets the whole set.
#
# Sign-in, permissions and secrets.
WHOLE_SIGN_IN := crates/login% crates/adapter-authzen/% crates/adapter-garam/% \
	crates/adapter-introspection/% crates/adapter-jwt/% crates/adapter-oidc/% crates/adapter-openbao/% \
	crates/adapter-distribution-token/% crates/authzen-client/% crates/jwt-signer/% \
	crates/oauth-client/% crates/spiffe-tls/% \
	$(addprefix crates/codehub/src/,web/% lib.rs login_role.rs settings.rs registry.rs mtls.rs postgres.rs) \
	$(addprefix crates/ch/src/,api.rs cli.rs command.rs login.rs state.rs token.rs) \
	$(addprefix crates/app/src/use_case/,organisation/% registry/packages.rs registry/registry_token.rs \
		assembly.rs index/browsing.rs checks/mod.rs checks/jobs.rs checks/run_jobs.rs checks/runners.rs \
		checks/runs.rs checks/secrets.rs checks/visibility.rs) \
	$(addprefix crates/app/src/domain/,organisation/% registry/image.rs checks/job_token.rs \
		checks/runner.rs checks/secret.rs) \
	$(foreach side,driven driving,$(addprefix crates/app/src/port/$(side)/,organisation/% checks/% registry/%)) \
	$(addprefix crates/adapter-postgres/src/,organisation/% checks/job_queue.rs checks/job_secrets.rs \
		checks/runner_registry.rs checks/runs.rs)
# What deletes or moves data.
WHOLE_DATA := crates/ledger/% crates/git-object/% crates/chunking/% crates/adapter-oci-layout/% \
	crates/adapter-s3/% crates/adapter-filesystem/% crates/adapter-zot/% crates/codehub/src/bundle.rs \
	$(addprefix crates/app/src/use_case/,ledger/% store/% workspaces/% discarding_objects.rs \
		checks/cache_refs.rs checks/first_parent.rs checks/last_green.rs checks/owed_checks_relay.rs \
		checks/post_land_checks.rs) \
	crates/app/src/domain/checks/revert.rs \
	$(foreach side,driven driving,$(addprefix crates/app/src/port/$(side)/,store/% ledger/% workspaces/%)) \
	$(addprefix crates/adapter-postgres/src/,ledger/% store/% workspaces/% registry/% retry.rs \
		checks/cache_refs.rs checks/check_planning.rs checks/owed_checks.rs)
# Hard to change once released: the schema, the public API, the stored formats and what is read from
# a repository's or a user's files.
WHOLE_RELEASED := crates/adapter-postgres/migrations/% crates/api-spec/% crates/adapter-http/src/% \
	crates/adapter-toml/% crates/adapter-git/% crates/ch/src/view.rs \
	$(addprefix crates/app/src/domain/,store/% ledger/% index/file_version.rs index/blame.rs \
		checks/check.rs checks/job.rs checks/run.rs registry/package.rs workspaces/draft.rs) \
	crates/app/src/use_case/checks/tree_checks.rs \
	$(addprefix crates/adapter-postgres/src/,conversion.rs database.rs)
# Isolation of jobs.
WHOLE_ISOLATION := crates/driver-% crates/job-agent/% crates/runner/% crates/codehub-runner/src/% \
	crates/layout-rule/% crates/object-cache/% crates/app/src/domain/checks/pool.rs
# What every check rests on: the build, the workflows, the services, what the end-to-end runs drive
# the programs with, and what the images and the web app are built from, none of which the changed
# set builds or runs as the whole set does.
WHOLE_BASE := %Cargo.toml Cargo.lock rust-toolchain.toml clippy.toml .config/% Makefile \
	$(addprefix .github/,CODEOWNERS dependabot.yml PULL_REQUEST_TEMPLATE.md ISSUE_TEMPLATE/%) \
	$(addprefix .github/workflows/,ci.yml images.yml garam-e2e.yml checks-selected.yml release.yml) \
	compose%.yaml dev/% .cargo/% .gitignore e2e/src/% e2e/examples/% crates/adapter-postgres/build.rs \
	deploy/%.Dockerfile .dockerignore \
	web/package.json web/package-lock.json web/.node-version

# Tests, the tools nothing serves from and the files of the app, the server, the database and ch that
# none of the five reasons covers. e2e/tests runs on main alone, so whoever changes one runs it
# (docs/convention/ci.md).
PART_TESTS := crates/app/tests/% crates/adapter-postgres/tests/% crates/codehub/tests/% \
	crates/adapter-http/tests/% crates/ch/tests/% crates/codehub-runner/tests/% e2e/tests/% \
	crates/test-support/% crates/adapter-memory/% loadtest/% replay/% .codehub/% \
	crates/actions-to-checks/% crates/adapter-github-actions/% crates/otlp-export/% \
	$(addprefix crates/app/src/,lib.rs observability.rs port/mod.rs port/driven/mod.rs \
		port/driving/mod.rs port/driven/index/% domain/mod.rs domain/checks/mod.rs \
		domain/checks/summary.rs domain/index/mod.rs domain/index/browsing.rs domain/registry/mod.rs \
		domain/workspaces/mod.rs domain/workspaces/diff.rs use_case/mod.rs use_case/environment.rs \
		use_case/checks/plan.rs use_case/registry/mod.rs use_case/index/%) \
	$(addprefix crates/adapter-postgres/src/,lib.rs primary.rs statements.rs index/% checks/mod.rs \
		checks/backlog.rs checks/job_rows.rs) \
	$(addprefix crates/codehub/src/,main.rs database_timing.rs npm.rs overload.rs readiness.rs \
		telemetry.rs tests.rs) \
	$(addprefix crates/ch/src/,cache.rs content.rs failure.rs lib.rs main.rs wire.rs command/%)
# The web app's screens and browser tests; signing in is the web role's, in Rust. The browser tests
# run on main alone.
PART_WEB := web/%
PART_CHART := deploy/helm/%
PART_PROSE := docs/% %.md
# The workflows that gate no merge and that no job of the whole set reads. No check reads them, so
# whoever changes one runs actionlint (docs/convention/ci.md).
PART_MANUAL := $(addprefix .github/workflows/,loadtest.yml replay.yml kind-faults.yml mutants.yml)

WHOLE_RULES := SIGN_IN DATA RELEASED ISOLATION BASE
PART_RULES := TESTS WEB CHART PROSE MANUAL
rule-of = $(firstword $(foreach r,$(WHOLE_RULES),$(if $(filter $(WHOLE_$(r)),$(1)),WHOLE_$(r))) \
	$(foreach r,$(PART_RULES),$(if $(filter $(PART_$(r)),$(1)),PART_$(r))) NO_RULE)
# Each changed file as <rule>:<path>.
CHOSEN = $(foreach f,$(CHANGED_FILES),$(call rule-of,$(f)):$(f))
CHECK_SET = $(strip $(if $(filter-out pull_request,$(GITHUB_EVENT_NAME))$(filter true,$(FULL_CHECKS))$(filter-out PART_%,$(CHOSEN)),whole,$(if $(CHANGED_FILES),changed,whole)))
NEEDED = $(if $(filter whole,$(CHECK_SET)),$(CI_TARGETS),lint format \
	$(if $(filter PART_WEB:%,$(CHOSEN)),web) $(if $(filter PART_CHART:%,$(CHOSEN)),helm-check) \
	$(if $(CHANGED_PACKAGES),test))
# The test shards: three in the whole set, one in the changed set, which takes fewer runners. A
# change to one of WIDE_PACKAGES, whose dependents hold four in five of the tests, takes three too:
# one shard of them runs past 7 minutes.
WIDE_PACKAGES := app adapter-memory test-support
SHARD_TOTAL = $(if $(filter whole,$(CHECK_SET))$(filter $(WIDE_PACKAGES),$(CHANGED_PACKAGES)),3,1)
# Where the outputs of `checks-selected` go: a workflow passes $$GITHUB_OUTPUT.
OUTPUT ?= /dev/null
unexport CHANGED_FILES CHOSEN NEEDED

# Prints what was chosen and why, and writes it for the jobs of a workflow to OUTPUT.
.PHONY: checks-selected
checks-selected:
	$(foreach c,$(CHOSEN),$(info checks-selected: $(subst :, names ,$(c))))
	$(info checks-selected: event "$(GITHUB_EVENT_NAME)", label full-checks "$(FULL_CHECKS)": the $(CHECK_SET) set)
	$(info checks-selected: runs before the merge: $(strip $(NEEDED))$(if $(filter changed,$(CHECK_SET)), ; packages tested with their dependents: $(or $(CHANGED_PACKAGES),none)))
	$(info checks-selected: left to the run on main: $(or $(strip $(if $(filter changed,$(CHECK_SET)),$(filter-out $(NEEDED),$(CI_TARGETS)) images e2e-garam tests-of-other-packages)),nothing))
	$(file >>$(OUTPUT),set=$(CHECK_SET))
	$(file >>$(OUTPUT),needed=$(strip $(NEEDED)))
	$(file >>$(OUTPUT),lint=$(strip $(filter lint format web helm-check without-garam,$(NEEDED))))
	$(file >>$(OUTPUT),packages=$(if $(filter changed,$(CHECK_SET)),$(CHANGED_PACKAGES)))
	$(file >>$(OUTPUT),tests=$(if $(filter test,$(NEEDED)),true,false))
	$(file >>$(OUTPUT),shards=$(if $(filter 3,$(SHARD_TOTAL)),[1$(COMMA)2$(COMMA)3],[1]))
	$(file >>$(OUTPUT),total=$(SHARD_TOTAL))
	@:

# Mutation testing of the domain ring and the use cases of landing, write-back, merge and
# compare-and-swap (.cargo/mutants.toml names the files). A mutant the tests of `app` do not
# kill, or that times out, fails the run; the report is in target/mutants. It is not part of
# `ci`: the nightly workflow runs it, a shard at a time (MUTANTS_SHARD=0/4 runs the first of four).
MUTANTS_JOBS ?= 2
MUTANTS_SHARD ?=

mutants:
	mkdir -p target
	cargo mutants --package app --test-tool nextest --cargo-arg=--locked --jobs $(MUTANTS_JOBS) $(if $(MUTANTS_SHARD),--shard $(MUTANTS_SHARD)) --output target/mutants

# Running containers are kept; pick up a changed image or configuration with
# `make services-down` and then `make services`.
services:
	docker compose --env-file dev/test.env up --detach --wait --wait-timeout 180 --no-recreate

services-down:
	docker compose --env-file dev/test.env down --volumes
