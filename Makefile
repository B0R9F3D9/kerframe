.DEFAULT_GOAL := help
SHELL := /bin/sh

# rsmpeg 0.18 targets FFmpeg 8.x. Use a local FFmpeg 8 install automatically when
# present (Linux setup script, /opt/ffmpeg8, or keg-only Homebrew ffmpeg@8) so the
# CLI and linked libraries come from one install instead of a system FFmpeg 9+.
FFMPEG8_PREFIX ?= $(shell for d in "$$HOME/.local/share/kerframe/ffmpeg8" "$$HOME/ffmpeg8" /opt/ffmpeg8 /opt/homebrew/opt/ffmpeg@8 /usr/local/opt/ffmpeg@8; do if [ -f "$$d/lib/pkgconfig/libavcodec.pc" ]; then printf '%s' "$$d"; break; fi; done)
UNAME_S := $(shell uname -s)
ifneq ($(strip $(FFMPEG8_PREFIX)),)
export PKG_CONFIG_PATH := $(FFMPEG8_PREFIX)/lib/pkgconfig$(if $(PKG_CONFIG_PATH),:$(PKG_CONFIG_PATH))
export PATH := $(FFMPEG8_PREFIX)/bin:$(PATH)
ifeq ($(UNAME_S),Linux)
export LD_LIBRARY_PATH := $(FFMPEG8_PREFIX)/lib$(if $(LD_LIBRARY_PATH),:$(LD_LIBRARY_PATH))
endif
endif

.PHONY: help verify verify-full fmt fmt-check check-ffmpeg lint lint-default lint-release test test-fast test-release \
	check-dag check-wgpu deny lint-deps deslop bench profile-build clean clean-stale

##@ Verify

verify: fmt-check check-ffmpeg check-dag check-wgpu lint-default lint test deny lint-deps deslop ## Full verification gate (soft-runs deny/machete/deslop if installed)

verify-full: verify lint-release test-release ## Verification gate including release clippy and tests

fmt-check: ## Check formatting
	cargo fmt --all -- --check

check-ffmpeg: ## Verify pkg-config resolves FFmpeg 8 (libavcodec 62.x)
	@set -eu; \
	version="$$(./scripts/pkg-config-ffmpeg8.sh --modversion libavcodec)"; \
	case "$$version" in \
		62.*) echo "FFmpeg OK: libavcodec $$version" ;; \
		*) echo "FFmpeg 8 is required (libavcodec 62.x), found $$version" >&2; exit 1 ;; \
	esac

lint-default: ## Clippy on default features (all targets, warnings denied)
	cargo clippy --workspace --all-targets -- -D warnings

lint: ## Clippy on all features and targets (warnings denied)
	cargo clippy --workspace --all-targets --all-features -- -D warnings

lint-release: ## Clippy in release profile
	cargo clippy --workspace --all-targets --release -- -D warnings

test: ## Run all workspace tests (debug profile)
	cargo test --workspace

test-fast: ## Run tests with cargo-nextest when installed, otherwise cargo test
	@if command -v cargo-nextest >/dev/null 2>&1; then \
		cargo nextest run --workspace; \
	else \
		echo "cargo-nextest not found; falling back to cargo test"; \
		cargo test --workspace; \
	fi

test-release: ## Run all workspace tests in release profile
	cargo test --workspace --release

check-dag: ## Enforce crate DAG: core has no internal/GPU/FFmpeg deps; mcp depends only on core
	@set -eu; \
	fail=0; \
	forbidden='^(wgpu|wgpu-core|wgpu-hal|wgpu-types|rsmpeg|rusty_ffmpeg|ffmpeg-sys-next|ffmpeg-next|iced|iced_wgpu|iced_renderer|tokio|rmcp)$$'; \
	core_tree="$$(cargo tree -p kerframe-core --edges normal --prefix none --no-dedupe -f '{p}')"; \
	bad_core_internal="$$(echo "$$core_tree" | awk '{print $$1}' | grep -E '^kerframe-' | grep -vx 'kerframe-core' | sort -u || true)"; \
	if [ -n "$$bad_core_internal" ]; then \
		echo "DAG violation: kerframe-core must have no internal kerframe-* dependencies"; \
		echo "$$bad_core_internal"; \
		fail=1; \
	fi; \
	if echo "$$core_tree" | awk '{print $$1}' | grep -Eq "$$forbidden"; then \
		echo "DAG violation: kerframe-core pulled a forbidden dependency"; \
		echo "$$core_tree" | awk '{print $$1}' | grep -E "$$forbidden" | sort -u; \
		fail=1; \
	fi; \
	mcp_tree="$$(cargo tree -p kerframe-mcp --edges normal --prefix none --no-dedupe -f '{p}')"; \
	bad_internal="$$(echo "$$mcp_tree" | awk '{print $$1}' | grep -E '^kerframe-' | grep -vx 'kerframe-mcp' | grep -vx 'kerframe-core' | sort -u || true)"; \
	if [ -n "$$bad_internal" ]; then \
		echo "DAG violation: kerframe-mcp may depend only on kerframe-core, found:"; \
		echo "$$bad_internal"; \
		fail=1; \
	fi; \
	if echo "$$mcp_tree" | awk '{print $$1}' | grep -Eq "$$forbidden"; then \
		echo "DAG violation: kerframe-mcp pulled a forbidden dependency"; \
		echo "$$mcp_tree" | awk '{print $$1}' | grep -E "$$forbidden" | sort -u; \
		fail=1; \
	fi; \
	if [ "$$fail" -ne 0 ]; then exit 1; fi; \
	echo "DAG OK: kerframe-core isolated; kerframe-mcp depends only on kerframe-core (and safe libs)"

check-wgpu: ## Ensure exactly one wgpu version (and one major) in the workspace
	@set -eu; \
	versions="$$(cargo tree --workspace --edges normal --prefix none --no-dedupe -f '{p}' | awk '$$1 == "wgpu" {print $$2}' | sed 's/^v//' | sort -u)"; \
	count="$$(echo "$$versions" | grep -c . || true)"; \
	majors="$$(echo "$$versions" | awk -F. 'NF {print $$1}' | sort -u | grep -c . || true)"; \
	if [ "$$count" -ne 1 ] || [ "$$majors" -ne 1 ]; then \
		echo "wgpu version check failed: expected exactly one wgpu version, found $$count:"; \
		echo "$$versions"; \
		exit 1; \
	fi; \
	echo "wgpu OK: $$versions"

deny: ## cargo-deny license/advisory/ban check (soft: skipped when cargo-deny is absent)
	@if command -v cargo-deny >/dev/null 2>&1; then \
		cargo deny check; \
	else \
		echo "cargo-deny not installed; skipping"; \
	fi

lint-deps: ## cargo-machete unused dependency check (soft: skipped when cargo-machete is absent)
	@if command -v cargo-machete >/dev/null 2>&1; then \
		cargo machete; \
	else \
		echo "cargo-machete not installed; skipping"; \
	fi

deslop: ## deslop-please architectural lint (soft: skipped when deslop-please is absent)
	@if command -v deslop-please >/dev/null 2>&1; then \
		deslop-please; \
	else \
		echo "deslop-please not installed; skipping"; \
	fi

##@ Develop

fmt: ## Format workspace
	cargo fmt --all

bench: ## Run workspace benchmarks
	cargo bench --workspace

profile-build: ## Build workspace with the profiling profile
	cargo build --workspace --profile profiling

clean: ## Remove Cargo build artifacts
	cargo clean

clean-stale: ## Remove stale temporary project files outside target/
	@find . -path ./target -prune -o -type f \( -name '*.tmp' -o -name '*.tmp-*' \) -exec rm -f {} +
	@echo "Removed stale temporary files"

##@ Help

help: ## Show this help
	@awk 'BEGIN {FS = ":.*## "} /^##@/ {printf "\n\033[1m%s\033[0m\n", substr($$0, 5); next} /^[a-zA-Z0-9_.-]+:.*## / {printf "  \033[36m%-16s\033[0m %s\n", $$1, $$2}' $(MAKEFILE_LIST)
