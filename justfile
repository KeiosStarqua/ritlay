set shell := ["bash", "-euo", "pipefail", "-c"]

# Build the release binary on the remote compile machine (never a local cargo build).
build:
    justrust remote build --release -p relay-cli
    test -x target/release/ritlay

# Run the workspace tests.
test:
    justrust test --workspace

# Type-check the workspace.
check:
    justrust check --workspace

# Format Rust sources.
fmt:
    cargo fmt --all

# Build and activate the Home Manager-managed `ritlay` command on this machine.
install: build
    home-manager switch --flake "$HOME/.config/home-manager#keios" -b backup
    command -v ritlay
    ritlay --version

# Show the CLI help.
help:
    @ritlay --help
