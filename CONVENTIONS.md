# Coding and review conventions

These conventions apply to every change in this repository.

## Code that earns its place

Start each change with an observable action and its expected result. A good first slice opens a file, pauses and restores the terminal on quit. A directory tree of future backends proves none of that.

- Start in a single Cargo package. Follow the flow from input to state change to effect. Introduce a crate when it removes a real dependency or serves an independent consumer.
- Give each mutable fact a clear owner. mpv owns playback time. The UI displays the last observation and may preview a seek target. Clear the preview when the engine confirms or rejects it.
- Model choices with exhaustive enums. Use distinct types for a media ID, a command ID and a timestamp where swapping them would compile. Represent unknown duration explicitly. Parse raw JSON at the IPC boundary.
- Prefer functions and concrete types. Extract a shared abstraction when callers share a contract and change together. Name modules for their job. Reject a generic manager or helper when its responsibility cannot be described precisely.
- Keep visibility narrow. Document public behavior and surprising invariants. A comment about why stdin belongs to the media pipe is useful. A comment announcing the next function call adds noise.
- Before adding a dependency, identify the behavior it supplies, alternatives already in the tree and build or licensing costs. Remove unused features and superseded paths in the same change.

## Failure and ownership

Use typed errors where the caller can recover differently. Add context at the application boundary and preserve the original cause. Handle malformed external data without panic. Explain any invariant behind an expect. Make cleanup failures observable without obscuring the original error.

Use scoped ownership for terminal modes and child processes. Give background work a cancellation path and join it on shutdown. Keep locks away from blocking I/O. Bound queues by the work they represent. Replace stale progress with the latest value. Do not drop a quit event.

Treat terminal text and media metadata as untrusted. Strip control sequences before display, escape OSD markup and pass arguments without a shell. Keep authentication headers out of logs. Separate paths from options. Limit IPC access to the current session. A theme cannot launch processes.

Prefer safe Rust. If native integration becomes necessary, isolate foreign calls behind an ownership-aware wrapper and document safety preconditions, callback lifetimes and teardown order. Test failure during initialization and shutdown.

## Verification people can repeat

Use a local fixture server and a controllable fake mpv peer for out-of-order replies, malformed input, disconnects and cancellation. Exercise the real child process separately. A fake cannot demonstrate subtitle rendering. PTY tests compare terminal flags before and after the operation. Real Kitty tests cover pixels, responsiveness and restoration.

For a bug, reproduce the failing behavior first. Make the smallest correction that addresses the cause and run the same case again. Test the adjacent route that shares the code. Review snapshots at the intended size. Reject tests that merely search implementation text or stop at an unrelated failure.

Run `make check` before a commit. CI runs the same on Ubuntu 26.04, whose mpv and FFmpeg are older than those on Arch. It stands for:

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --locked --release
```

A parser of outside data has a test with made-up input as well; `src/fuzz.rs` makes it. A test that needs a program CI installs may skip without it here, but never there. Real-terminal checks (pixels, responsiveness, restoration in kitty) cannot run in CI; record them in the pull request.

## Review before merging

Ask what a viewer can now do. Trace one normal path and one failure to the final state. Inspect the diff for duplicated policy, stale flags, overbroad error suppression and unrelated formatting. Remove speculative hooks and dead fallback code. A lint exception belongs at the narrowest justified site.

Include reproduction steps, actual check outcomes and remaining uncertainty. Performance claims need comparable before and after observations. Visible changes need real-size captures. A clean build cannot establish smooth playback.

Background: [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/), [the Rustonomicon on FFI](https://doc.rust-lang.org/nomicon/ffi.html) and [Writing an architecture document](https://matklad.github.io/2021/02/06/ARCHITECTURE.md.html).
