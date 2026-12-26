# Contributing to GitSpace

Thank you for your interest in contributing to GitSpace.

## Prerequisites

- **Rust**: Pinned in [rust-toolchain.toml](rust-toolchain.toml) (`1.100.1`, Edition `2024`).
- **Git**: System Git installed and available on `PATH`.
- **Platform**: Currently developed and verified on Apple Silicon macOS. Linux and Windows builds have not yet been runtime-verified.
- **Resource Budget**: On 16 GB RAM machines, run builds, Clippy, and tests serially (`-j 1`) to avoid memory pressure.

## Architecture Boundaries

GitSpace uses a strict 5-crate layered workspace:

- `gitspace-domain`: Pure domain models, AST, four-layer policy resolution, DAG validation, diff/conflict parsing. **Zero GPUI, zero I/O, zero Git subprocesses.**
- `gitspace-application`: Use cases, ports, plan/approval orchestration, and MCP protocol logic.
- `gitspace-git`: Controlled system Git adapter, cancellation tokens, shadow checkpoint store, and CI/CD Git operations.
- `gitspace-workspace`: Local persistence, lock isolation, SQLite FTS5 v2 index, `DirChangeWatcher`, `repo_ops`, CI/CD v2 engine, AI agents, and MCP transports.
- `gitspace-desktop`: Native desktop UI using `gpui-kit` as the sole GPUI source, built-in themes catalog (`themes/`), and CLI entry routing.

Keep changes minimal and scoped to the affected crate. Never introduce a second GPUI source or hardcode customer names, fixed branches, or private endpoints.

## Code Quality & Static Lints

Workspace lints in [Cargo.toml](Cargo.toml) apply to **all targets** (including tests):

- `unsafe_code = "forbid"`
- `missing_docs = "deny"` (document public items concisely with purpose, side effects, and failure conditions)
- `clippy::unwrap_used = "deny"` and `clippy::expect_used = "deny"` (return `Result` or handle errors explicitly)

## Local Verification Commands

Run serially (`-j 1`) from the repository root:

```sh
# 1. Formatting
cargo fmt --all -- --check

# 2. Workspace Clippy (warnings as errors, all targets)
cargo clippy --locked --workspace --all-targets --no-deps -j 1 -- -D warnings

# 3. Desktop compile check & core unit tests
cargo check-desktop
cargo test --locked -j 1 -p gitspace-domain --lib
cargo test --locked -j 1 -p gitspace-application --lib
cargo test --locked -j 1 -p gitspace-git --lib
cargo test --locked -j 1 -p gitspace-workspace --lib

# 4. Desktop unit tests
cargo test --locked -j 1 -p gitspace-desktop --bin gitspace

# 5. Isolated integration & stress suites
cargo test --locked -j 1 -p gitspace-workspace --test registration -- --test-threads=1
cargo test --locked -j 1 -p gitspace-workspace --test perf_stress -- --test-threads=1
```

CI runs formatting, workspace Clippy (`--all-targets`), core library unit tests, and desktop binary unit tests via [.github/workflows/ci.yml](.github/workflows/ci.yml). The isolated `registration` and `perf_stress` suites are executed locally.

## Pull Request Checklist

- [ ] Changes stay inside the agreed task scope and isolated worktree.
- [ ] New configurable behavior documents defaults, override layers, conflict handling, and tests.
- [ ] All verification commands executed and actual pass/fail counts reported (along with any unverified manual/cross-platform scope).
- [ ] **Desensitization check**: Zero private customer names, local absolute paths, internal IPs, company emails, or plaintext secrets anywhere in code, tests, or docs.
- [ ] No unintended changes to `Cargo.lock`.

## License

By contributing to GitSpace, you agree that your contributions will be licensed under the same dual license (`MIT OR Apache-2.0`): see [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).
