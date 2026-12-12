.PHONY: test lint build clean

test:
	cargo test --release

lint:
	cargo clippy --all-targets -- -D warnings

build:
	cargo build --release
	mkdir -p bin && cp target/release/mltlint bin/mltlint

clean:
	rm -rf bin/ target/
