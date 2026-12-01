# Notes for agents

See the README for what kitbuf is, how it works and how to check changes
(`cargo clippy --all-targets && cargo test`).

## Goals

- Minimal: a small public API, little impact on binary size, quick to compile.
- An easy to use, high level API, with top performance.

## Non-goals

- Panic safety. A panic may leave the terminal in a bad state (alternate
  screen, raw mode, the panic message lost). Don't add panic hooks, unwind
  guards or other machinery to restore it.
