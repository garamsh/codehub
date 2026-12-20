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

.PHONY: lint format test e2e e2e-garam test-pg-modes e2e-gaon loadtest loadtest-smoke build images ci mutants services services-down

lint:
	CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets --locked

format:
	cargo fmt --all --check

# Starts the check services (compose.yaml) and runs the workspace tests, without the e2e
# package (the default nextest profile leaves it out), with the CODEHUB_TEST_* variables of
# dev/test.env. A run that selects no test fails. The services stay up afterwards;
# `make services-down` stops them.
test: services
	cargo nextest run --workspace --locked --no-tests=fail $(TEST_ARGS)
	cargo test --doc --workspace --locked

# Runs the e2e package (the nextest profile e2e), against the same services and variables as `test`,
# on the binaries `build` produced. The registry tests (names containing registry_) need Distribution v3 (ADR
# 0053), whose image is public: the recipe generates throwaway keys, adds the registry, a profile of
# compose.yaml, to the running check services without recreating them, and removes the registry, its
# bucket service and the keys at every exit; the registry's bucket stays in the store, which
# `services-down` removes. Name them in TEST_ARGS to run only them, as `make e2e TEST_ARGS=registry_`.
# The one shell line is make's missing "always run" step: a trap that removes them on any exit.
e2e: export CODEHUB_REGISTRY_E2E_DIR := $(CURDIR)/target/registry-e2e
e2e: export CODEHUB_E2E_COMPOSE := $(CURDIR)/compose.yaml
e2e: export CODEHUB_E2E_COMPOSE_ENV := $(CURDIR)/dev/test.env
e2e: build services
	trap 'docker compose --env-file dev/test.env --profile registry rm --stop --force --volumes registry registry-bucket; rm -rf "$$CODEHUB_REGISTRY_E2E_DIR"' EXIT INT TERM; \
	rm -rf "$$CODEHUB_REGISTRY_E2E_DIR" && mkdir -p "$$CODEHUB_REGISTRY_E2E_DIR" && "$(BIN)/examples/garam_keys" "$$CODEHUB_REGISTRY_E2E_DIR" && \
	docker compose --env-file dev/test.env --profile registry up --detach --wait --wait-timeout 90 --no-recreate registry && \
	cargo nextest run --workspace --profile e2e --locked --no-tests=fail -E 'not test(garam_) and not test(pg_modes_)' $(TEST_ARGS)

# The e2e tests whose names contain garam_ run against garam's published images, the garam profile
# of compose.yaml, which the garam-e2e workflow alone may pull, so `e2e` skips them and this target
# runs them: it generates throwaway keys, brings the profile up with `up --wait` as a project of
# its own, runs them, and removes the project, its volumes and the keys at every exit. Needs the
# images in the local Docker image store; it is not part of `ci`.
# The one shell line is make's missing "always run" step: a trap that removes the stack on any exit,
# the test's failure and an interrupt included.
e2e-garam: export CODEHUB_GARAM_E2E_DIR := $(CURDIR)/target/garam-e2e
e2e-garam: export CODEHUB_GARAM_E2E_CA := $(CURDIR)/target/garam-e2e/ca.crt
e2e-garam: export CODEHUB_GARAM_E2E_COMPOSE := $(CURDIR)/compose.yaml
e2e-garam: export CODEHUB_GARAM_E2E_USER := $(shell id -u):$(shell id -g)
e2e-garam: build services
	trap 'docker compose --env-file dev/test.env -p $(CODEHUB_GARAM_E2E_PROJECT) --profile garam down --volumes --remove-orphans; rm -rf "$$CODEHUB_GARAM_E2E_DIR"' EXIT INT TERM; \
	rm -rf "$$CODEHUB_GARAM_E2E_DIR" && mkdir -p "$$CODEHUB_GARAM_E2E_DIR" && "$(BIN)/examples/garam_keys" "$$CODEHUB_GARAM_E2E_DIR" && \
	docker compose --env-file dev/test.env -p $(CODEHUB_GARAM_E2E_PROJECT) --profile garam up --detach --wait --wait-timeout 180 gateway && \
	cargo nextest run --workspace --profile e2e --locked --no-tests=fail -E 'binary_id(e2e::garam)'

# The tests whose names begin pg_modes_ run against the profile pg-modes of compose.yaml (ADR 0054):
# a primary, a standby and PgBouncer, as a project of its own, brought up with `up --wait`, torn
# down with its volumes at every exit, so the check services stay up. The failover test stops the
# primary, so it runs after the others, which share it.
test-pg-modes: export CODEHUB_PG_MODES_COMPOSE := $(CURDIR)/compose.yaml
test-pg-modes: export CODEHUB_PG_MODES_ENV := $(CURDIR)/dev/test.env
test-pg-modes: build services
	trap 'docker compose --env-file dev/test.env -p $(CODEHUB_PG_MODES_PROJECT) --profile pg-modes down --volumes --remove-orphans' EXIT INT TERM; \
	docker compose --env-file dev/test.env -p $(CODEHUB_PG_MODES_PROJECT) --profile pg-modes up --detach --wait --wait-timeout 180 pg-standby pgbouncer && \
	cargo nextest run --workspace --profile e2e --locked --no-tests=fail -E 'binary_id(e2e::pg_modes) and not test(pg_modes_failover)' && \
	cargo nextest run --workspace --profile e2e --locked --no-tests=fail -E 'binary_id(e2e::pg_modes) and test(pg_modes_failover)'

# The live tests of the gaon driver (crates/codehub-runner/tests/gaon_live.rs) against a gaon-apiserver
# built from the commit pinned in dev/gaon/env.sh and run with etcd under RBAC: it builds the server
# in a container, starts the stack, runs the tests and removes the stack at every exit. It needs
# Docker and the two public images pinned there, and network access to fetch gaon; it is not part
# of `ci`.
e2e-gaon:
	sh dev/gaon/run.sh

# The load harness against two codehub replicas and the check services: a smoke run of every
# scenario in the debug build, which fails on an unexpected status or a replica that dies. The
# loadtest and codehub binaries are the ones `build` produced.
loadtest-smoke: build services
	"$(BIN)/loadtest" --scenario all --agents 4 --duration 5

# The full run for the scale baseline: release binaries, 200 agents, LOADTEST_DURATION seconds per
# scenario; the figures are also written to target/loadtest.json.
LOADTEST_DURATION ?= 60

loadtest: services
	cargo build --locked --release -p codehub -p loadtest
	cargo run --locked --release -p loadtest -- --scenario all --agents 200 --duration $(LOADTEST_DURATION) --json target/loadtest.json

build:
	cargo build --workspace --all-targets --locked

# Builds the server and runner images (deploy/), then runs each image's binary with --help and
# checks that it runs as a user other than root. IMAGE_VERSION and IMAGE_REVISION are the
# image's version and revision labels.
IMAGE_VERSION ?= dev
IMAGE_REVISION ?= $(shell git rev-parse HEAD)

images:
	set -eu; \
	for name in server runner; do \
		image=codehub/$$name:$(IMAGE_VERSION); \
		docker build -f deploy/$$name.Dockerfile \
			--build-arg IMAGE_VERSION=$(IMAGE_VERSION) --build-arg IMAGE_REVISION=$(IMAGE_REVISION) \
			-t $$image .; \
		docker run --rm $$image --help; \
		uid=$$(docker run --rm --entrypoint id $$image -u); \
		size=$$(docker image inspect --format '{{.Size}}' $$image); \
		echo "images: $$image runs as uid $$uid, $$size bytes"; \
		test "$$uid" != 0; \
	done

# The check services start while lint, format and build run: pulling their images and waiting for
# them to be healthy takes as long as those three together and needs no compile, and the tests after
# them need the services up. The three run one after another, in that order, in their own recipe.
ci:
	$(MAKE) -j2 services ci-compile
	$(MAKE) helm-check
	$(MAKE) test e2e test-pg-modes loadtest-smoke

# Lints the chart (deploy/helm/codehub), renders it for each set of values in its ci/ directory and
# reports how many sets and objects (a set that renders no object fails), then asserts what the
# garam values render: the routes, the key mounts and what the chart refuses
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
# takes long and needs kind; the kind-faults workflow runs it on demand.
.PHONY: kind-faults
kind-faults:
	$(MAKE) images
	cargo build -p loadtest --locked
	deploy/helm/tests/kind-faults.sh

.PHONY: ci-compile
ci-compile:
	$(MAKE) lint
	$(MAKE) format
	$(MAKE) build

# A fast local check, not the gate: `ci` stays the whole set. It lints the workspace, which only
# re-lints the packages changed since the last run and their dependents, and runs the tests of the
# packages that differ from origin/main (committed, staged, unstaged and untracked files) and of
# every package that depends on them. A change to a workspace-wide file runs every test. The e2e
# package (left out by the default nextest profile) and the doc tests are left to `ci`.
CHANGED_FILES := $(shell { git diff --name-only origin/main; git ls-files --others --exclude-standard; } | sort -u)
CHANGED_PACKAGES := $(shell printf '%s\n' $(CHANGED_FILES) | sed -n 's|^crates/\([^/]*\)/.*|\1|p' | sort -u)
CHANGED_WIDE := $(filter Cargo.toml Cargo.lock clippy.toml rust-toolchain.toml Makefile .config/% dev/test.env,$(CHANGED_FILES))
EMPTY :=
SPACE := $(EMPTY) $(EMPTY)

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
