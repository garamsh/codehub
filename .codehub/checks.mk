# The targets .codehub/checks.toml runs, each a target of the Makefile with what a check job needs
# around it: what is downloaded stays in the job's directory, so a run leaves no state on the
# runner's host but the check's declared cache, and the build cache keeps what was built for
# dependencies alone.
export CARGO_HOME := $(CURDIR)/.cargo-home
export CARGO_TARGET_DIR := $(CURDIR)/target
export CARGO_INCREMENTAL := 0
export npm_config_cache := $(CURDIR)/.npm-cache
export PLAYWRIGHT_BROWSERS_PATH := $(CURDIR)/.playwright

# What `lint` and `test` say at the end of their output, which is what is kept of it, about the
# cache: whether one was restored and how large, the seconds from the job's directory being made to
# the command starting (the sources and the cache are fetched in them), how many of the libraries
# kept were built by this run, and the size kept. Restored files are dated 1970, so a library newer
# than the mark was built.
CACHE_BEFORE = fetched=$$(($$(date +%s) - $$(stat -c %W .))); \
	restored=$$(du -sh target 2>/dev/null | cut -f1); touch .started
LIBRARIES = find target \( -name '*.rlib' -o -name '*.rmeta' \)
CACHE_AFTER = echo "cache: restored $${restored:-none}; fetched in $$fetched s; built $$($(LIBRARIES) -newer .started | wc -l) of $$($(LIBRARIES) | wc -l) libraries; kept $$(du -sh target | cut -f1)"

.PHONY: check-format check-web check-lint check-test

check-format:
	$(MAKE) -f Makefile format

check-web:
	$(MAKE) -f Makefile web

# The workspace's own outputs are removed before the cache is kept.
check-lint:
	$(CACHE_BEFORE); status=0; $(MAKE) -f Makefile lint || status=$$?; \
	cargo clean --workspace || status=$$?; $(CACHE_AFTER); exit $$status

# The services come down however the tests end.
check-test:
	$(CACHE_BEFORE); status=0; $(MAKE) -f Makefile helm-check test without-garam e2e e2e-web test-pg-modes loadtest-smoke || status=$$?; \
	$(MAKE) -f Makefile services-down || status=$$?; \
	cargo clean --workspace || status=$$?; $(CACHE_AFTER); exit $$status
