CONFIG ?= config.yaml
CARGO ?= cargo

.DEFAULT_GOAL := run

.PHONY: run serve build release test check fmt clean help

run: serve

serve:
	$(CARGO) run -- serve --config $(CONFIG)

build:
	$(CARGO) build

release:
	$(CARGO) build --release

test:
	$(CARGO) test

check:
	$(CARGO) check

fmt:
	$(CARGO) fmt

clean:
	$(CARGO) clean

help:
	@printf "Targets:\n"
	@printf "  make run [CONFIG=config.yaml]   Run the server (default)\n"
	@printf "  make serve [CONFIG=config.yaml] Alias for run\n"
	@printf "  make build                      Build debug binary\n"
	@printf "  make release                    Build release binary\n"
	@printf "  make test                       Run tests\n"
	@printf "  make check                      Run cargo check\n"
	@printf "  make fmt                        Format code\n"
	@printf "  make clean                      Clean build artifacts\n"
