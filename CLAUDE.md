# CLAUDE.md — EVM Node Assessment

## Scope discipline
- Only implement what's in the phase currently active. Do not pre-build bonus features
  (node distribution, parallel execution) unless explicitly asked to start that phase.
- If a requirement is ambiguous, make the simplest reasonable choice and document it in
  a `## Design Decisions` section of the README rather than asking — we're on a deadline.

## Code quality
- Idiomatic Rust: `Result<T, E>` for fallibility, no `unwrap()`/`expect()` outside tests,
  proper error types via `thiserror`.
- Run `cargo fmt` and `cargo clippy -- -D warnings` before considering any phase complete.
- Small, single-responsibility modules. No god files.

## Testing
- Each phase that touches behavior (not pure scaffolding) gets at least one test before
  moving to the next phase.
- The final integration test (deploy → interact → mine → verify receipt/state → restart →
  verify persisted state) is mandatory and must actually pass, not just compile.

## Documentation
- Every public function/struct gets a doc comment explaining *why*, not just *what*.
- README.md at project root: setup, how to run, how to test, architecture overview,
  what's implemented, what's explicitly out of scope and why.

## Process
- After finishing each phase: run build + tests, report pass/fail, summarize what was
  built, and wait for confirmation before starting the next phase.
- Commit after each completed phase with a clear message (if git is initialized).
