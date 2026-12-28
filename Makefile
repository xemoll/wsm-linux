# wsm-linux — macOS on Linux/KVM at wind speed.
# C++23 engine (engine/) + Rust workspace (crates/).

PREFIX      ?= /usr/local
DESTDIR     ?=
ENGINE_DIR  ?= engine/build
BUILD_TYPE  ?= Release
CMAKE       ?= cmake
CARGO       ?= cargo
NPROC       ?= 1
export CARGO_BUILD_JOBS ?= $(NPROC)
export RUST_TEST_THREADS ?= $(NPROC)
VERSION     := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

.RECIPEPREFIX = >

.PHONY: all build engine rust test test-engine test-rust bench e2e install uninstall dist clean fmt clippy check check-gen gates doctor

all: build

build: engine rust

engine:
>$(CMAKE) -S engine -B $(ENGINE_DIR) -DCMAKE_BUILD_TYPE=$(BUILD_TYPE) -DHAYATE_NATIVE=OFF
>$(CMAKE) --build $(ENGINE_DIR) -j $(NPROC)

rust:
>$(CARGO) build --release --locked --workspace

test: test-engine test-rust

test-engine: engine
>ctest --test-dir $(ENGINE_DIR) --output-on-failure

test-rust:
>$(CARGO) test --workspace --locked

bench: rust
>./target/release/wsm-linux bench --iterations 500

e2e: build
>bash scripts/e2e.sh

doctor: build
>./target/release/wsm-linux doctor

fmt:
>$(CARGO) fmt --all -- --check

clippy:
>$(CARGO) clippy --workspace --all-targets -- -D warnings

check-gen:
>python3 scripts/gen-rust-data.py --check

check: check-gen test clippy fmt

# Full gate including generated tables; mirrors CI (scripts/check.sh).
gates:
>JOBS=$(NPROC) bash scripts/check.sh

install: build
>install -d $(DESTDIR)$(PREFIX)/bin
>install -m 0755 target/release/wsm-linux target/release/hayated target/release/hayate-tui $(DESTDIR)$(PREFIX)/bin/
>ln -sfn wsm-linux $(DESTDIR)$(PREFIX)/bin/hayate
>install -m 0755 $(ENGINE_DIR)/hayate-engine $(DESTDIR)$(PREFIX)/bin/hayate-engine
>install -d $(DESTDIR)$(PREFIX)/share/hayate/modprobe.d
>install -m 0644 configs/config.example.toml $(DESTDIR)$(PREFIX)/share/hayate/config.example.toml
>install -m 0644 configs/hayate-kvm.conf $(DESTDIR)$(PREFIX)/share/hayate/modprobe.d/hayate-kvm.conf
>install -m 0644 configs/90-hayate-hugepages.conf $(DESTDIR)$(PREFIX)/share/hayate/90-hayate-hugepages.conf
>install -d $(DESTDIR)$(PREFIX)/share/systemd/user
>sed 's|^ExecStart=.*|ExecStart=$(PREFIX)/bin/hayated|' configs/hayated.service > $(DESTDIR)$(PREFIX)/share/systemd/user/hayated.service
>install -d $(DESTDIR)$(PREFIX)/share/doc/hayate/docs
>install -m 0644 README.md LICENSE NOTICE $(DESTDIR)$(PREFIX)/share/doc/hayate/
>install -m 0644 docs/*.md $(DESTDIR)$(PREFIX)/share/doc/hayate/docs/

uninstall:
>rm -f $(DESTDIR)$(PREFIX)/bin/wsm-linux $(DESTDIR)$(PREFIX)/bin/hayate $(DESTDIR)$(PREFIX)/bin/hayated $(DESTDIR)$(PREFIX)/bin/hayate-tui $(DESTDIR)$(PREFIX)/bin/hayate-engine
>rm -f $(DESTDIR)$(PREFIX)/share/systemd/user/hayated.service
>rm -rf $(DESTDIR)$(PREFIX)/share/hayate $(DESTDIR)$(PREFIX)/share/doc/hayate

PACKAGE := wsm-linux-$(VERSION)
BINARY := $(PACKAGE)-x86_64-linux

dist: export RUSTFLAGS := $(RUSTFLAGS) --remap-path-prefix=$(HOME)=/build
dist: build
>mkdir -p dist
>tar --exclude='.git' --exclude='.env*' --exclude='*.qcow2' --exclude='*.img' --exclude='*.dmg' --exclude='*.fd' --exclude='*.pem' --exclude='*.key' --exclude='*.part' --exclude='*.tmp' --exclude='*.log' --exclude='__pycache__' --owner=0 --group=0 --transform='s,^,$(PACKAGE)/,' -czf dist/$(PACKAGE).tar.gz Cargo.toml Cargo.lock crates Makefile README.md LICENSE NOTICE .gitignore .github/workflows engine/src engine/tests engine/CMakeLists.txt configs docs scripts packaging/PKGBUILD
>mkdir -p dist/$(BINARY)/docs
>install -m 0755 target/release/wsm-linux target/release/hayated target/release/hayate-tui $(ENGINE_DIR)/hayate-engine dist/$(BINARY)/
>install -m 0644 LICENSE NOTICE README.md dist/$(BINARY)/
>install -m 0644 docs/*.md dist/$(BINARY)/docs/
>tar -C dist --owner=0 --group=0 -czf dist/$(BINARY).tar.gz $(addprefix $(BINARY)/,wsm-linux hayated hayate-tui hayate-engine LICENSE NOTICE README.md $(wildcard docs/*.md))
>cd dist && sha256sum $(PACKAGE).tar.gz $(BINARY).tar.gz > SHA256SUMS

clean:
>rm -rf target dist
>rm -rf $(ENGINE_DIR)
