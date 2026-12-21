.DEFAULT_GOAL := help

ARCH ?= $(shell uname -m | sed 's/aarch64/arm64/')
YOPASS_VERSION := $(shell scripts/next-version.sh upstream)
DDB_IMAGE := amazon/dynamodb-local:latest
BUILD_IMAGE := public.ecr.aws/amazonlinux/amazonlinux:2023
TARGET_DIR := $(or $(CARGO_TARGET_DIR),target)

.PHONY: help
help: ## List targets
	@grep -E '^[a-z-]+:.*## ' $(MAKEFILE_LIST) | awk -F':.*## ' '{printf "  %-20s %s\n", $$1, $$2}'

.PHONY: fmt
fmt: ## Format code
	cargo fmt

.PHONY: lint
lint: ## Check formatting and run clippy
	cargo fmt --check
	cargo clippy --all-targets --locked -- -D warnings

.PHONY: test
test: ## Run tests (needs DynamoDB Local: make dynamodb)
	cargo test --locked

.PHONY: vuln
vuln: ## Check dependencies for known vulnerabilities (needs cargo-audit)
	cargo audit

.PHONY: check
check: lint test ## Lint and test

.PHONY: dynamodb
dynamodb: ## Start DynamoDB Local on :8000
	docker run -d --rm --name yopass-serverless-ddb -p 8000:8000 $(DDB_IMAGE) -jar DynamoDBLocal.jar -inMemory -sharedDb

.PHONY: build-lambda
build-lambda: ## Build dist/bootstrap and dist/yopass-serverless_lambda_$(ARCH).zip on Amazon Linux 2023
	YOPASS_VERSION=$(YOPASS_VERSION) cargo build --release --locked --bin bootstrap
	mkdir -p dist
	cp $(TARGET_DIR)/release/bootstrap dist/bootstrap
	cd dist && rm -f yopass-serverless_lambda_$(ARCH).zip && zip -X -q yopass-serverless_lambda_$(ARCH).zip bootstrap

.PHONY: build-lambda-docker
build-lambda-docker: ## build-lambda in an Amazon Linux 2023 container (ARCH=x86_64|arm64)
	docker run --rm --platform linux/$(subst x86_64,amd64,$(ARCH)) -v "$(CURDIR)":/work -w /work \
		-e CARGO_TARGET_DIR=/work/target/al2023-$(ARCH) $(BUILD_IMAGE) sh -c '\
		dnf install -y -q gcc gcc-c++ cmake clang make perl tar gzip zip findutils >/dev/null && \
		curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain none && \
		. /root/.cargo/env && rustup toolchain install && make build-lambda ARCH=$(ARCH)'

.PHONY: e2e
e2e: ## Run dist/bootstrap in the Lambda emulator against DynamoDB Local
	scripts/e2e.sh $(ARCH)
