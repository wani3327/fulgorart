.PHONY: build check test run-web run-cli docker-build-cli

# make run-cli ARGS="import local ./images" or make run-cli -- tag --input ./image.jpg
ifeq ($(firstword $(MAKECMDGOALS)),run-cli)
TARGET_ARGS := $(wordlist 2,$(words $(MAKECMDGOALS)),$(MAKECMDGOALS))
%:
	@:
endif

build:
	cargo build --workspace --locked

check:
	cargo check --workspace --locked

test:
	cargo test --workspace --locked

run-web:
	cargo run --locked --bin fulgorart-web

run-cli:
	cargo run --locked --bin fulgorart-cli -- $(or $(ARGS),$(TARGET_ARGS))

VARIANT ?= full
CLI_IMAGE ?= fulgorart-cli:$(if $(filter full,$(VARIANT)),latest,$(VARIANT))

docker-build-cli:
	docker build -f crates/cli/Dockerfile --target $(VARIANT) -t $(CLI_IMAGE) .
