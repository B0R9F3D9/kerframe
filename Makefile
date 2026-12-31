.DEFAULT_GOAL := help
SHELL := /bin/sh

# rsmpeg 0.18 targets FFmpeg 8.x. Use a local FFmpeg 8 install automatically when
# present (Linux setup script, /opt/ffmpeg8, or keg-only Homebrew ffmpeg@8) so the
# CLI and linked libraries come from one install instead of a system FFmpeg 9+.
FFMPEG8_PREFIX ?= $(shell for d in "$$HOME/.local/share/kerframe/ffmpeg8" "$$HOME/ffmpeg8-gpl" "$$HOME/ffmpeg8" /opt/ffmpeg8 /opt/homebrew/opt/ffmpeg@8 /usr/local/opt/ffmpeg@8; do if [ -f "$$d/lib/pkgconfig/libavcodec.pc" ]; then printf '%s' "$$d"; break; fi; done)
UNAME_S := $(shell uname -s)
ifneq ($(strip $(FFMPEG8_PREFIX)),)
export PKG_CONFIG_PATH := $(FFMPEG8_PREFIX)/lib/pkgconfig$(if $(PKG_CONFIG_PATH),:$(PKG_CONFIG_PATH))
export PATH := $(FFMPEG8_PREFIX)/bin:$(PATH)
ifeq ($(UNAME_S),Linux)
export LD_LIBRARY_PATH := $(FFMPEG8_PREFIX)/lib$(if $(LD_LIBRARY_PATH),:$(LD_LIBRARY_PATH))
endif
endif

.NOTPARALLEL:
MAKEFLAGS += --no-print-directory

CARGO ?= cargo
TARGET_DIR ?= $(or $(CARGO_TARGET_DIR),target)
ifneq (,$(filter command line environment,$(origin TARGET_DIR)))
CARGO_TARGET_DIR := $(TARGET_DIR)
export CARGO_TARGET_DIR
endif

OS_NAME := $(shell uname -s 2>/dev/null || echo unknown)
ifneq (,$(filter MINGW% MSYS% CYGWIN%,$(OS_NAME)))
OS_NAME := Windows
endif
ifeq ($(OS),Windows_NT)
OS_NAME := Windows
EXE ?= .exe
else ifeq ($(OS_NAME),Windows)
EXE ?= .exe
else
EXE ?=
endif

DENY_LOG_LEVEL ?= error
ARGS ?=
PROJECT ?=
INPUT ?=
OUT ?=
ENCODER ?=
RESOLUTION ?= both
SCENE ?= 2layer
FORMAT ?= nv12
PROFILE_ARGS ?= bench --synthetic --resolution 4k --frames 180
EFFECTIVE_PROFILE_ARGS = $(if $(ARGS),$(ARGS),$(PROFILE_ARGS))
GPU_TOOL ?= auto
FRAME_TOOL ?= auto
RGP_FRAME ?= 1200

##@ Verify

.PHONY: verify verify-full gate fmt fmt-check check check-all-features check-release check-ffmpeg \
	check-dag check-wgpu lint lint-default lint-release lint-release-all-features lint-fix deny lint-deps deslop

gate: fmt-check check-ffmpeg check-wgpu lint-default test check-dag deslop deny lint-deps ## Full quality gate (fmt, clippy, tests, DAG, deslop, deny, lint-deps)

verify: fmt-check check-ffmpeg check-dag check-wgpu lint-default lint test deny lint-deps deslop ## Full verification gate (soft-runs deny/machete/deslop if installed)

verify-full: verify lint-release lint-release-all-features test-all-features test-release smoke-cli ## Full verification gate adding release clippy/tests, all-features tests, and CLI smoke

fmt: ## Format workspace
	$(CARGO) fmt --all

fmt-check: ## Check formatting
	$(CARGO) fmt --all -- --check

check: ## Type-check all workspace targets
	$(CARGO) check --workspace --all-targets

check-all-features: ## Type-check all workspace targets with all features
	$(CARGO) check --workspace --all-targets --all-features

check-release: ## Type-check all workspace targets in release profile
	$(CARGO) check --workspace --all-targets --release

check-ffmpeg: ## Verify the FFmpeg 8 ABI, GPL configuration and required codecs
ifneq ($(OS_NAME),Windows)
	@set -eu; \
	version="$$(./scripts/pkg-config-ffmpeg8.sh --modversion libavcodec)"; \
	case "$$version" in \
		62.*) echo "FFmpeg OK: libavcodec $$version" ;; \
		*) echo "FFmpeg 8 is required (libavcodec 62.x), found $$version" >&2; exit 1 ;; \
	esac
endif
	bash scripts/check-ffmpeg.sh "$(if $(FFMPEG8_PREFIX),$(FFMPEG8_PREFIX)/bin/ffmpeg,ffmpeg)"

# kerframe-render reaches rsmpeg/rusty_ffmpeg transitively through kerframe-media, so its
# FFmpeg ban applies to direct dependencies. CLI reaches design only through UI.
check-dag: ## Enforce workspace dependencies and UI module boundaries
	@set -eu; \
	fail=0; \
	checked=""; \
	tree_deps() { \
		crate="$$1"; depth="$$2"; \
		set -- -p "$$crate" --all-features --edges normal --prefix none -f '{p}'; \
		if [ -n "$$depth" ]; then set -- "$$@" --depth "$$depth"; fi; \
		tree="$$($(CARGO) tree --locked "$$@")" || exit 1; \
		printf '%s\n' "$$tree" | awk 'NF {print $$1}' | sort -u; \
	}; \
	check_internal() { \
		checked="$$checked $$1"; \
		deps="$$(tree_deps "$$1" "")"; \
		bad="$$(printf '%s\n' "$$deps" | grep -E '^kerframe-' | grep -Ev "$$2" || true)"; \
		if [ -n "$$bad" ]; then \
			echo "DAG violation: $$1 has disallowed internal dependencies:"; \
			echo "$$bad"; \
			fail=1; \
		fi; \
	}; \
	check_forbidden() { \
		deps="$$(tree_deps "$$1" "$$3")"; \
		bad="$$(printf '%s\n' "$$deps" | grep -E "$$2" || true)"; \
		if [ -n "$$bad" ]; then \
			echo "DAG violation: $$1 pulled forbidden dependencies:"; \
			echo "$$bad"; \
			fail=1; \
		fi; \
	}; \
	check_direct_forbidden() { \
		direct="$$($(CARGO) tree --locked -p "$$1" --all-features --edges normal --depth 1 --prefix none -f '{p}' | awk 'NF {print $$1}' | sort -u)"; \
		bad="$$(printf '%s\n' "$$direct" | grep -E "$$2" | grep -Ev "^$$1$$" || true)"; \
		if [ -n "$$bad" ]; then \
			echo "DAG violation: $$1 has disallowed direct dependencies:"; \
			echo "$$bad"; \
			fail=1; \
		fi; \
	}; \
	check_internal kerframe-core '^kerframe-core$$'; \
	check_forbidden kerframe-core '^(wgpu|wgpu-.*|rsmpeg|rusty_ffmpeg|ffmpeg-.*|iced.*|cpal|tokio|rmcp)$$' ""; \
	check_internal kerframe-mcp '^kerframe-(core|mcp)$$'; \
	check_forbidden kerframe-mcp '^(wgpu|wgpu-.*|rsmpeg|rusty_ffmpeg|ffmpeg-.*|iced.*|cpal)$$' ""; \
	check_internal kerframe-design '^kerframe-design$$'; \
	check_forbidden kerframe-design '^(rsmpeg|rusty_ffmpeg|ffmpeg-.*|cpal|rmcp|rfd|clap|anyhow)$$' ""; \
	check_internal kerframe-session '^kerframe-(core|media|audio|render|session)$$'; \
	check_forbidden kerframe-session '^(iced.*|kerframe-design|kerframe-mcp|rmcp|rfd|clap|anyhow)$$' ""; \
	check_internal kerframe-media '^kerframe-(core|media)$$'; \
	check_forbidden kerframe-media '^(wgpu|wgpu-.*|iced.*|cpal|rmcp)$$' ""; \
	check_internal kerframe-audio '^kerframe-(core|audio)$$'; \
	check_forbidden kerframe-audio '^(rsmpeg|rusty_ffmpeg|ffmpeg-.*|wgpu|wgpu-.*|iced.*|kerframe-render|kerframe-media|kerframe-ui|kerframe-mcp)$$' ""; \
	check_internal kerframe-render '^kerframe-(core|render)$$'; \
	check_forbidden kerframe-render '^(rsmpeg|rusty_ffmpeg|ffmpeg-.*|cpal|iced.*|kerframe-media|kerframe-audio|kerframe-ui|kerframe-mcp)$$' ""; \
	check_internal kerframe-ui '^kerframe-(core|media|audio|render|session|design|ui)$$'; \
	check_forbidden kerframe-ui '^(kerframe-cli|kerframe-mcp|rmcp)$$' ""; \
	check_direct_forbidden kerframe-ui '^kerframe-(media|audio)$$'; \
	check_internal kerframe-cli '^kerframe-(core|media|audio|render|session|design|ui|mcp|cli)$$'; \
	check_forbidden kerframe-cli '^kerframe-design$$' 1; \
	workspace="$$($(CARGO) tree --locked --workspace --edges normal --depth 0 --prefix none -f '{p}')"; \
	members="$$(printf '%s\n' "$$workspace" | awk 'NF {print $$1}' | sort -u)"; \
	if [ "$$members" != "$$(printf '%s\n' $$checked | sort -u)" ]; then \
		echo "DAG violation: workspace members differ from checked crates:"; \
		echo "$$members"; \
		exit 1; \
	fi; \
	if [ "$$fail" -ne 0 ]; then exit 1; fi
	@find crates/kerframe-ui/src -type f -name '*.rs' -exec awk -f scripts/check-ui.awk {} +
	@echo "DAG OK: workspace dependencies and UI module boundaries"

check-wgpu: ## Ensure exactly one wgpu version (and one major) in the workspace
	@set -eu; \
	versions="$$($(CARGO) tree --locked --workspace --edges normal --prefix none --no-dedupe -f '{p}' | awk '$$1 == "wgpu" {print $$2}' | sed 's/^v//' | sort -u)"; \
	count="$$(echo "$$versions" | grep -c . || true)"; \
	majors="$$(echo "$$versions" | awk -F. 'NF {print $$1}' | sort -u | grep -c . || true)"; \
	if [ "$$count" -ne 1 ] || [ "$$majors" -ne 1 ]; then \
		echo "wgpu version check failed: expected exactly one wgpu version, found $$count:"; \
		echo "$$versions"; \
		exit 1; \
	fi; \
	naga="$$(awk '$$1 == "name" && $$3 == "\"naga\"" {getline; gsub(/"/, "", $$3); print $$3}' Cargo.lock)"; \
	if [ "$$(echo "$$naga" | grep -c . || true)" -ne 1 ] || [ "$${naga%.*}" != "$${versions%.*}" ]; then \
		echo "Expected one Naga version matching wgpu $$versions major.minor, found $$naga"; \
		exit 1; \
	fi; \
	echo "wgpu $$versions and Naga $$naga OK"

lint-default: ## Clippy on default features (all targets, warnings denied)
	$(CARGO) clippy --workspace --all-targets -- -D warnings

lint: ## Clippy on all features and targets (warnings denied)
	$(CARGO) clippy --workspace --all-targets --all-features -- -D warnings

lint-release: ## Clippy in release profile
	$(CARGO) clippy --workspace --all-targets --release -- -D warnings

lint-release-all-features: ## Clippy in release profile with all features
	$(CARGO) clippy --workspace --all-targets --release --all-features -- -D warnings

lint-fix: ## Automatically apply Clippy suggestions where possible
	$(CARGO) clippy --workspace --all-targets --all-features --fix --allow-dirty --allow-staged

deny: ## cargo-deny license/advisory/ban check (soft: skipped when cargo-deny is absent)
	@if command -v cargo-deny >/dev/null 2>&1; then \
		$(CARGO) deny --log-level $(DENY_LOG_LEVEL) check; \
	else \
		echo "cargo-deny not installed; skipping"; \
	fi

lint-deps: ## cargo-machete unused dependency check (soft: skipped when cargo-machete is absent)
	@if command -v cargo-machete >/dev/null 2>&1; then \
		$(CARGO) machete; \
	else \
		echo "cargo-machete not installed; skipping"; \
	fi

deslop: ## deslop-please architectural lint (soft: skipped when deslop-please is absent)
	@if command -v deslop-please >/dev/null 2>&1; then \
		deslop-please $(if $(wildcard .deslop-please.allow),--allow .deslop-please.allow); \
	else \
		echo "deslop-please not installed; skipping"; \
	fi

##@ Tests

.PHONY: test test-fast test-all-features test-release test-verbose \
	test-core test-media test-audio test-render test-ui test-mcp smoke-cli

test: ## Run all workspace tests (debug profile; ARGS=test_name to filter)
	$(CARGO) test --workspace $(if $(ARGS),-- $(ARGS))

test-fast: ## Run tests with cargo-nextest plus doctests when installed, otherwise cargo test
	@if command -v cargo-nextest >/dev/null 2>&1; then \
		$(CARGO) nextest run --workspace $(if $(ARGS),-- $(ARGS)) && \
		$(CARGO) test --workspace --doc $(if $(ARGS),-- $(ARGS)); \
	else \
		echo "cargo-nextest not found; falling back to cargo test"; \
		$(CARGO) test --workspace $(if $(ARGS),-- $(ARGS)); \
	fi

test-all-features: ## Run all workspace tests with all features
	$(CARGO) test --workspace --all-features $(if $(ARGS),-- $(ARGS))

test-release: ## Run all workspace tests in release profile
	$(CARGO) test --workspace --release $(if $(ARGS),-- $(ARGS))

test-verbose: ## Run workspace tests with captured output shown (ARGS=test_name to filter)
	$(CARGO) test --workspace -- --nocapture $(ARGS)

test-core: ## Run kerframe-core tests (ARGS=test_name to filter)
	$(CARGO) test -p kerframe-core $(if $(ARGS),-- $(ARGS))

test-media: ## Run kerframe-media tests (ARGS=test_name to filter)
	$(CARGO) test -p kerframe-media $(if $(ARGS),-- $(ARGS))

test-audio: ## Run kerframe-audio tests (ARGS=test_name to filter)
	$(CARGO) test -p kerframe-audio $(if $(ARGS),-- $(ARGS))

test-render: ## Run kerframe-render tests (ARGS=test_name to filter)
	$(CARGO) test -p kerframe-render $(if $(ARGS),-- $(ARGS))

test-ui: ## Run kerframe-ui tests (ARGS=test_name to filter)
	$(CARGO) test -p kerframe-ui $(if $(ARGS),-- $(ARGS))

test-mcp: ## Run kerframe-mcp tests (ARGS=test_name to filter)
	$(CARGO) test -p kerframe-mcp $(if $(ARGS),-- $(ARGS))

smoke-cli: ## Build release CLI and verify `kerframe doctor --skip-encoder-probe --json` emits valid JSON
	$(CARGO) build --release -p kerframe-cli --bin kerframe
	@set -eu; \
	bin="$(TARGET_DIR)/release/kerframe$(EXE)"; \
	out="$(TARGET_DIR)/tmp/kerframe-doctor-smoke.json"; \
	bundle="$(TARGET_DIR)/tmp/kerframe-doctor-smoke.zip"; \
	diag="$(TARGET_DIR)/tmp/kerframe-doctor-smoke-diag"; \
	rm -rf "$$diag"; \
	rm -f "$$out" "$$bundle"; \
	mkdir -p "$$(dirname "$$out")" "$$diag"; \
	KERFRAME_DIAGNOSTICS_DIR="$$diag" "$$bin" doctor --skip-encoder-probe --output "$$bundle" --json > "$$out"; \
	test -s "$$out"; \
	test -s "$$bundle" || { echo "doctor bundle was not written" >&2; exit 1; }; \
	if command -v jq >/dev/null 2>&1; then \
		jq -e 'type == "object"' "$$out" >/dev/null; \
	elif command -v python3 >/dev/null 2>&1; then \
		python3 -c 'import json, sys; json.load(open(sys.argv[1], encoding="utf-8"))' "$$out"; \
	else \
		grep -Eq '^\{' "$$out" || { echo "doctor output is not JSON" >&2; exit 1; }; \
	fi; \
	echo "CLI smoke OK: doctor JSON"

##@ Build

.PHONY: build-release

build-release: check-ffmpeg ## Build final release binary with Linux $ORIGIN/lib FFmpeg rpath
	KERFRAME_RELEASE_BUILD=1 $(CARGO) build --release -p kerframe-cli

##@ Run & CLI

.PHONY: editor editor-release render probe encoders doctor

editor: ## Launch GUI editor in debug mode (PROJECT=demo.kerframe.json)
	$(CARGO) run -p kerframe-cli --bin kerframe -- editor $(if $(strip $(PROJECT)),"$(PROJECT)") $(ARGS)

editor-release: ## Launch GUI editor in release mode (PROJECT=demo.kerframe.json)
	$(CARGO) run --release -p kerframe-cli --bin kerframe -- editor $(if $(strip $(PROJECT)),"$(PROJECT)") $(ARGS)

render: ## Render project in release mode (PROJECT=..., OUT=...)
	@test -n "$(strip $(PROJECT))" || { echo "usage: make render PROJECT=project.kerframe.json OUT=out.mp4" >&2; exit 1; }
	@test -n "$(strip $(OUT))" || { echo "usage: make render PROJECT=project.kerframe.json OUT=out.mp4" >&2; exit 1; }
	$(CARGO) run --release -p kerframe-cli --bin kerframe -- render "$(PROJECT)" "$(OUT)" $(if $(strip $(ENCODER)),--encoder "$(ENCODER)") $(ARGS)

probe: ## Probe media file/sequence and print JSON metadata (INPUT=clip.mp4)
	@test -n "$(strip $(INPUT))" || { echo "usage: make probe INPUT=clip.mp4" >&2; exit 1; }
	$(CARGO) run -p kerframe-cli --bin kerframe -- probe "$(INPUT)" $(ARGS)

encoders: ## Detect working FFmpeg encoders on this machine (ARGS=--json)
	$(CARGO) run -p kerframe-cli --bin kerframe -- encoders $(ARGS)

doctor: ## Print diagnostics and write a bundle (PROJECT=..., OUT=..., ARGS="--skip-encoder-probe --json")
	$(CARGO) run -p kerframe-cli --bin kerframe -- doctor $(if $(strip $(PROJECT)),--project "$(PROJECT)") $(if $(strip $(OUT)),--output "$(OUT)") $(ARGS)

##@ Benchmarks & Profiling

.PHONY: bench bench-synthetic bench-input bench-project bench-crates \
	profile-build profile-cpu profile-gpu profile-frame

bench: bench-synthetic ## Alias for bench-synthetic (release `kerframe bench`)

bench-synthetic: ## Run synthetic pipeline benchmark in release (RESOLUTION=both SCENE=2layer FORMAT=nv12)
	$(CARGO) run --release -p kerframe-cli --bin kerframe -- bench --synthetic --resolution $(RESOLUTION) --scene $(SCENE) --format $(FORMAT) $(ARGS)

bench-input: ## Run pipelined benchmark on a media file in release (INPUT=clip.mp4)
	@test -n "$(strip $(INPUT))" || { echo "usage: make bench-input INPUT=clip.mp4 [ENCODER=...]" >&2; exit 1; }
	$(CARGO) run --release -p kerframe-cli --bin kerframe -- bench --input "$(INPUT)" --pipelined $(if $(strip $(ENCODER)),--encoder "$(ENCODER)") $(ARGS)

bench-project: ## Run pipelined benchmark on a project in release (PROJECT=demo.kerframe.json)
	@test -n "$(strip $(PROJECT))" || { echo "usage: make bench-project PROJECT=project.kerframe.json [ENCODER=...]" >&2; exit 1; }
	$(CARGO) run --release -p kerframe-cli --bin kerframe -- bench --project "$(PROJECT)" --pipelined $(if $(strip $(ENCODER)),--encoder "$(ENCODER)") $(ARGS)

bench-crates: ## Run workspace Criterion benchmarks
	$(CARGO) bench --workspace $(ARGS)

profile-build: ## Build CLI binary with the profiling profile
	$(CARGO) build --profile profiling -p kerframe-cli --bin kerframe

profile-cpu: profile-build ## CPU profile with samply (ARGS=... overrides PROFILE_ARGS)
	@command -v samply >/dev/null 2>&1 || { echo "samply not found; install with: cargo install samply" >&2; exit 1; }
	@mkdir -p "$(TARGET_DIR)/profiles"
	@set -ef; \
	ts=$$(date +%Y%m%d-%H%M%S); \
	out="$(TARGET_DIR)/profiles/cpu-$$ts.json.gz"; \
	samply record -o "$$out" -- "$(TARGET_DIR)/profiling/kerframe$(EXE)" $(EFFECTIVE_PROFILE_ARGS); \
	echo "CPU profile: $$out"

profile-gpu: profile-build ## GPU timeline trace (auto: xctrace / nsys / rgp; GPU_TOOL=...)
	@mkdir -p "$(TARGET_DIR)/profiles"
	@set -ef; \
	ts=$$(date +%Y%m%d-%H%M%S); \
	bin="$(TARGET_DIR)/profiling/kerframe$(EXE)"; \
	tool="$(GPU_TOOL)"; \
	if [ "$$tool" = "auto" ]; then \
		if [ "$(OS_NAME)" = "Darwin" ]; then tool="xctrace"; \
		elif command -v nsys >/dev/null 2>&1; then tool="nsys"; \
		elif [ "$(OS_NAME)" = "Linux" ] && [ -e /sys/module/amdgpu ]; then tool="rgp"; \
		else tool="unavailable"; fi; \
	fi; \
	case "$$tool" in \
		xctrace) \
			command -v xcrun >/dev/null 2>&1 || { echo "xcrun/xctrace not found" >&2; exit 1; }; \
			out="$(TARGET_DIR)/profiles/metal-$$ts.trace"; \
			rc=0; \
			xcrun xctrace record --template 'Metal System Trace' --output "$$out" --launch -- "$$bin" $(EFFECTIVE_PROFILE_ARGS) || rc=$$?; \
			echo "Open: open \"$$out\""; \
			exit $$rc ;; \
		nsys) \
			command -v nsys >/dev/null 2>&1 || { echo "nsys not found; install Nsight Systems" >&2; exit 1; }; \
			out="$(TARGET_DIR)/profiles/nsys-$$ts"; \
			rc=0; \
			nsys profile --trace=vulkan,osrt -o "$$out" -- "$$bin" $(EFFECTIVE_PROFILE_ARGS) || rc=$$?; \
			echo "Open: nsys-ui \"$$out.nsys-rep\""; \
			exit $$rc ;; \
		rgp) \
			rc=0; \
			MESA_VK_TRACE=rgp MESA_VK_TRACE_FRAME=$(RGP_FRAME) "$$bin" $(EFFECTIVE_PROFILE_ARGS) || rc=$$?; \
			echo "RGP capture requested for frame $(RGP_FRAME); move the generated .rgp dump into $(TARGET_DIR)/profiles"; \
			exit $$rc ;; \
		*) \
			echo "GPU profiler unavailable (GPU_TOOL=$$tool); install xctrace/nsys or set GPU_TOOL=xctrace|nsys|rgp" >&2; \
			exit 1 ;; \
	esac

profile-frame: profile-build ## Capture one GPU frame (FRAME_TOOL=auto: Metal / RenderDoc / ngfx)
	@mkdir -p "$(TARGET_DIR)/profiles"
	@set -ef; \
	bin="$(TARGET_DIR)/profiling/kerframe$(EXE)"; \
	tool="$(FRAME_TOOL)"; \
	if [ "$$tool" = "auto" ]; then \
		if [ "$(OS_NAME)" = "Darwin" ]; then tool="metal"; \
		elif command -v renderdoccmd >/dev/null 2>&1; then tool="renderdoc"; \
		elif command -v ngfx-capture >/dev/null 2>&1; then tool="ngfx"; \
		else tool="unavailable"; fi; \
	fi; \
	case "$$tool" in \
		metal) \
			echo "Metal capture: METAL_CAPTURE_ENABLED=1 (open the trace in Xcode Metal Debugger)"; \
			METAL_CAPTURE_ENABLED=1 "$$bin" $(EFFECTIVE_PROFILE_ARGS) ;; \
		renderdoc) \
			command -v renderdoccmd >/dev/null 2>&1 || { echo "renderdoccmd not found" >&2; exit 1; }; \
			renderdoccmd capture -c "$(TARGET_DIR)/profiles/frame-$$(date +%Y%m%d-%H%M%S)" -- "$$bin" $(EFFECTIVE_PROFILE_ARGS) ;; \
		ngfx) \
			command -v ngfx-capture >/dev/null 2>&1 || { echo "ngfx-capture not found" >&2; exit 1; }; \
			ngfx-capture --exe "$$bin" --args '$(EFFECTIVE_PROFILE_ARGS)' ;; \
		*) \
			echo "Frame capture tool unavailable (FRAME_TOOL=$$tool); install renderdoccmd/ngfx-capture or set FRAME_TOOL=metal|renderdoc|ngfx" >&2; \
			exit 1 ;; \
	esac

##@ Cleanup

.PHONY: clean clean-tmp clean-stale

clean: ## Remove Cargo build artifacts
	$(CARGO) clean

clean-tmp: ## Remove stale temporary project files outside target/
	@find . -path ./target -prune -o -type f \( -name '*.tmp' -o -name '*.tmp-*' \) -exec rm -f {} +
	@echo "Removed stale temporary files"

clean-stale: ## Remove target artifacts older than 14 days via cargo-sweep, or report target size
	@if command -v cargo-sweep >/dev/null 2>&1; then \
		echo "$(CARGO) sweep --time 14"; \
		$(CARGO) sweep --time 14; \
	else \
		echo "cargo-sweep not found; install with: cargo install cargo-sweep"; \
		if [ -d "$(TARGET_DIR)" ]; then du -sh "$(TARGET_DIR)"; else echo "$(TARGET_DIR) does not exist"; fi; \
	fi

##@ Help

.PHONY: help

help: ## Show this help
	@awk 'BEGIN {FS = ":.*## "} /^##@/ {printf "\n\033[1m%s\033[0m\n", substr($$0, 5); next} /^[a-zA-Z0-9_.-]+:.*## / {printf "  \033[36m%-26s\033[0m %s\n", $$1, $$2}' $(MAKEFILE_LIST)
