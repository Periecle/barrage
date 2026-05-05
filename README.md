# barrage

Next-generation HTTP load generator. See `loadgen-design.md` for the design document.

## Status

Phase 1 (MVP) — HTTP/1.1 only, YAML config, terminal + JSON output. Linux is the
production target (io_uring); macOS works for development via the kqueue driver.

## Quickstart

```bash
cargo build --release
./target/release/barrage validate path/to/scenario.yaml
./target/release/barrage run     path/to/scenario.yaml
```

## Layout

```
crates/
  barrage-core      runtime primitives: TokenBucket, WorkerCore, VUser
  barrage-scenario  YAML schema, plan, validator, weighted alias sampler
  barrage-http      HTTP/1.1 client, per-core ConnPool, async DNS
  barrage-metrics   HDR histograms, lossless aggregator, terminal + JSON output
  barrage-cli       binary; clap, signal handling, orchestrator
  barrage-bench     criterion benches (CI gate values)
```

## Build matrix

| OS      | Driver       | Default features            |
|---------|--------------|-----------------------------|
| Linux   | epoll        | yes (legacy)                |
| Linux   | io_uring     | opt-in: `--features iouring`|
| macOS   | kqueue       | yes (legacy)                |

The MVP is correct on every platform; throughput targets in §15 of the design
document apply on Linux + io_uring.
