# Semlar development mode

Semlar is a Laravel Rust learning repository. Laravel Rust is the default for application architecture. Replacing it requires an explicit project decision.

- Use native development builds and checks on Apple Silicon macOS.
- Do not use Docker or Docker Buildx.
- Do not build, cross-compile, or package for non-Apple-Silicon targets.
- Use `scripts/clean-rust` for requested cleanup of local Cargo build artifacts.
