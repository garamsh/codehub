# The targets .codehub/checks.toml runs, each a target of the Makefile with what a check job needs
# around it: what is downloaded stays in the job's directory, so a run leaves no state on the
# runner's host but the check's declared cache, and the build cache keeps what was built for
# dependencies alone.
export CARGO_HOME := $(CURDIR)/.cargo-home
export CARGO_TARGET_DIR := $(CURDIR)/target
export CARGO_INCREMENTAL := 0
export npm_config_cache := $(CURDIR)/.npm-cache
export PLAYWRIGHT_BROWSERS_PATH := $(CURDIR)/.playwright

.PHONY: check-format check-web check-lint check-test

check-format:
	$(MAKE) -f Makefile format

check-web:
	$(MAKE) -f Makefile web

# The workspace's own outputs are removed before the cache is kept.
check-lint:
	status=0; $(MAKE) -f Makefile lint || status=$$?; \
	cargo clean --workspace || status=$$?; exit $$status

# The services come down however the tests end.
check-test:
	status=0; $(MAKE) -f Makefile helm-check test without-garam e2e e2e-web test-pg-modes loadtest-smoke || status=$$?; \
	$(MAKE) -f Makefile services-down || status=$$?; \
	cargo clean --workspace || status=$$?; exit $$status
