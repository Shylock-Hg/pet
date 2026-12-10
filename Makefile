.PHONY: all build test lint fmt run daemon snapshot android-check clean

all: fmt lint test build

build:
	cargo build --workspace

release:
	cargo build --release -p pet-desktop -p petd -p petctl

test:
	cargo test --workspace

lint:
	cargo clippy --workspace --all-targets -- -D warnings

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all --check

run:
	cargo run -p pet-desktop

daemon:
	cargo run -p petd

snapshot:
	cargo run -p pet-render --example snapshot -- docs/screenshot.png

android-check:
	rustup target add aarch64-linux-android
	cargo check -p pet-android --target aarch64-linux-android

clean:
	cargo clean
