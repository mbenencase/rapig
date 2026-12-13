.PHONY: build release load soak check-scripts


release:
	cargo build --release

test:
	cargo test

run:
	cargo run

check:
	cargo fmt
	cargo clippy
	cargo test

load:
	scripts/load-test.sh

soak:
	scripts/soak-test.sh $(if $(DURATION),--duration "$(DURATION)")

check-scripts:
	if command -v shellcheck >/dev/null 2>&1; then \
		shellcheck scripts/*.sh; \
	else \
		docker run --rm --volume "$(CURDIR):/repo" --workdir /repo --entrypoint shellcheck rhysd/actionlint:1.7.12 scripts/*.sh; \
	fi
