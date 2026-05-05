# Нагрузочный инструмент нового поколения — Design Document

**Codename:** `barrage`
**Status:** Pre-implementation design (rev. 2)
**Author:** Architecture session
**Date:** May 2026
**Document version:** 2.0

> Rev. 2 changes vs. rev. 1: added coordinated-omission handling, corrected Monoio
> cancellation-safety pattern, replaced per-VUser pool with per-core pool, dropped the
> in-house HPACK decoder (use `hpack` crate), added DNS / fd / time-sync / auth /
> error-taxonomy / output-schema / performance-budget sections, tightened ADRs.

---

## 0. Document Conventions

- **MUST / SHOULD / MAY** follow RFC 2119.
- Code blocks are illustrative; final type signatures may differ in minor detail.
- Performance numbers in §15 are commitments enforced by benchmark gates (§18).
- ADR = Architecture Decision Record (§20). When in doubt about a design choice, the
  ADR is authoritative; prose elsewhere is explanatory.

---

## 1. Executive Summary

`barrage` is a Linux-only HTTP/1.1 + HTTP/2 load generator written in Rust on top of
**Monoio** (io_uring, thread-per-core, owned-buffer I/O). Configuration is declarative
**YAML** for the common case and embedded **Lua 5.4** (`mlua`) for full programmability.
Latency is recorded with **HDR histograms**, corrected for **coordinated omission**, and
losslessly merged across cores and across distributed agents. A single statically linked
binary runs in three modes: `solo`, `--leader`, `--agent`.

Primary differentiation vs. k6 / wrk / Vegeta:

| Concern | barrage | k6 | wrk | Vegeta |
|---|---|---|---|---|
| Per-core io_uring | yes | no | no (epoll) | no (Go runtime) |
| Coordinated-omission correct by default | yes | partial | yes (wrk2) | partial |
| HTTP/2 client | native, owned-buffer | yes | no | yes |
| Scripting | YAML + Lua | JS | Lua (limited) | none |
| Distributed | leader/agent built-in | k6 cloud | external | external |
| Binary size / deps | single, no runtime | requires k6 runtime | C, libluajit | single Go |

---

## 2. Goals and Non-Goals

### 2.1 Goals
- **Throughput**: ≥ 1.5× wrk on the same hardware for HTTP/1.1 keep-alive at p99 ≤ 1 ms target.
- **Latency-measurement accuracy**: coordinated-omission-corrected percentiles within HDR
  precision (3 sig. fig., 1 µs–60 s range) of a sequential single-flow ground truth.
- **Two configuration surfaces**: YAML for ≈80% of use cases, Lua for fully custom flows.
- **Reproducibility**: same seed → same scenario draws, same Poisson sequence, identical output.
- **Distributed**: single leader, N agents, lossless histogram merge, time-aligned phases.
- **Load shaping**: constant rate, ramped, stepped, Poisson arrival, closed-loop.
- **Self-contained**: single statically linked binary, glibc + Linux kernel ≥ 5.10.
- **Operational fitness**: structured logs, Prometheus metrics, JSON results, deterministic
  exit codes for CI gating.

### 2.2 Non-Goals
- Windows / macOS support (Linux + io_uring only).
- HTTP/3 / QUIC, gRPC, WebSocket, raw TCP — future work, not v1.
- Browser/UI front-end. CLI + structured outputs only.
- JavaScript scripting (Lua is the explicit choice; see ADR-3).
- Recording or replaying real traffic (separate tool).
- Functional/contract testing — checks are fail-counted, not assertion-driven (§11).

### 2.3 Performance Targets (commitments)

| Metric | Target | Conditions |
|---|---|---|
| Per-core HTTP/1.1 throughput | ≥ 100k req/s | keep-alive, 1 KiB resp, 5 ms target lat, no body parse |
| Per-core HTTP/2 throughput | ≥ 60k req/s | one connection multiplexed, 1 KiB resp |
| Cold start to first request | ≤ 200 ms | YAML scenario, no TLS, no DNS |
| Steady-state heap allocations / req | 0 | hot path, after warm-up |
| Latency record overhead | ≤ 30 ns | `Histogram::record_correct` |
| Histogram aggregation, 8 cores → 1 | ≤ 5 ms | per 1 s aggregation cycle |
| End-to-end clock skew across distributed agents | ≤ 5 ms | NTP-synchronised hosts |

These are enforced in CI by `criterion` benchmark gates (§18). Regressions block merge.

---

## 3. Concepts and Terminology

### 3.1 Open vs. Closed Workload Model

This is the central distinction in load testing and `barrage` makes it explicit.

- **Open model (rate-driven)**: requests are dispatched on a wall-clock schedule
  independent of in-flight count. Mimics real user arrivals. RPS is the primary control;
  latency is the *output*. Saturation manifests as growing latency. This is the default
  for `arrival_mode: constant | poisson`.

- **Closed model (concurrency-driven)**: a fixed number of VUsers loop
  `request → wait for response → think_time → request`. RPS is *emergent*. Mimics fixed
  user populations. Saturation manifests as queueing on the client side (think `wrk`).
  Selected by `arrival_mode: closed` plus `vusers: N`.

Mixing the two in one stage is forbidden by the validator. Different stages may use
different modes.

### 3.2 Coordinated Omission

In an open-model test, when the system under test (SUT) slows down, the load generator
itself blocks (it is also single-threaded per VUser). It then fails to dispatch the
"next" request on schedule. A naive measurement records only the latency of requests
that did complete — it omits the latency that *would have been* recorded for the
"missed" requests. This produces dramatically optimistic p99/p999 numbers.

**barrage records two values per completed request**:

- `service_time = response_received - request_actually_sent`
- `intended_latency = response_received - intended_start_time`

`intended_start_time` is determined by the rate schedule, not by when the VUser actually
got around to sending. The HDR histogram is populated via
`Histogram::record_correct(service_time, expected_interval_ns)` (HdrHistogram-rs API),
which automatically backfills synthetic values for the gap between intended and actual
start. See §10.2 for implementation.

Coordinated-omission compensation applies **only in open-model**. In closed model there
is no schedule, only the observed `service_time`.

### 3.3 Glossary

| Term | Definition |
|---|---|
| **WorkerCore** | One OS thread, pinned to one CPU, running one Monoio runtime. Owns its VUsers, connection pool, and histograms. |
| **VUser** | Virtual user. A `monoio::spawn_local` task on a WorkerCore. Holds a Lua coroutine (Lua mode) or a stateless YAML iterator. |
| **Phase / Stage** | Contiguous interval of the load profile (e.g. ramp-up, steady, ramp-down). Identified by index and name. |
| **Authority** | `(scheme, host, port)`. The granularity at which connections are pooled. |
| **ScenarioPlan** | Canonical internal representation of a scenario. Both YAML and Lua compile to this. `Send + Sync`, shared via `Arc`. |
| **Service time** | `t(response) − t(request actually written)`. |
| **Intended latency** | `t(response) − t(scheduled dispatch)`. CO-corrected. |
| **Warm-up** | Initial period (default 5 s, configurable) during which connections, TLS sessions, Lua VMs are primed. **Excluded from final histograms.** |

---

## 4. High-Level Architecture

```
┌────────────────────────────────────────────────────────────┐
│                        barrage CLI                         │
│         clap arg parsing → Mode { Solo | Leader | Agent }  │
└────────────┬───────────────────────────────────────────────┘
             ▼
┌────────────────────────────────────────────────────────────┐
│                Orchestrator (single thread)                 │
│  • Loads + validates ScenarioPlan (YAML or Lua source)     │
│  • Spawns N WorkerCore threads (default = CPU count)       │
│  • Drives phase transitions via control channel            │
│  • Aggregates per-second snapshots from all cores          │
│  • In leader mode: also accepts agents over TCP            │
└──────┬─────────────────────────────────────────────────────┘
       │  control: crossbeam::Sender<ControlMsg>
       │  metrics: crossbeam::Receiver<CoreSnapshot>
       ├──────────────────────────────────────────┐
       ▼                                          ▼
┌──────────────────┐                   ┌──────────────────┐
│  WorkerCore 0    │       …           │  WorkerCore N-1  │
│  (Monoio thread, │                   │                  │
│   CPU-pinned)    │                   │                  │
│                  │                   │                  │
│  ┌─────────────┐ │                   │  ┌─────────────┐ │
│  │ Scheduler   │ │  drives           │  │ Scheduler   │ │
│  │ (rate gate) │ │                   │  │ (rate gate) │ │
│  └──────┬──────┘ │                   │  └──────┬──────┘ │
│         │ Rc<RefCell<TokenBucket>>   │         │        │
│  ┌──────▼──────┐ │                   │  ┌──────▼──────┐ │
│  │ VUser tasks │ │                   │  │ VUser tasks │ │
│  │ (spawn_local│ │                   │  │             │ │
│  │  coroutines)│ │                   │  │             │ │
│  └──────┬──────┘ │                   │  └──────┬──────┘ │
│         │ Rc<RefCell<ConnPool>>      │         │        │
│  ┌──────▼──────┐ │                   │  ┌──────▼──────┐ │
│  │ ConnPool    │ │  per-Authority    │  │ ConnPool    │ │
│  │ H1 + H2     │ │  shared in core   │  │             │ │
│  └──────┬──────┘ │                   │  └──────┬──────┘ │
│         │        │                   │         │        │
│  ┌──────▼──────┐ │                   │  ┌──────▼──────┐ │
│  │ HDR Histo   │ │  thread-local,    │  │ HDR Histo   │ │
│  │ (per-phase, │ │  no atomics       │  │             │ │
│  │  per-scen.) │ │  on hot path      │  │             │ │
│  └─────────────┘ │                   │  └─────────────┘ │
└──────────────────┘                   └──────────────────┘
       │ CoreSnapshot every 1 s
       ▼
┌────────────────────────────────────────────────────────────┐
│                    Aggregator (separate thread)             │
│  • Merges HDR histograms (lossless `Histogram::add`)       │
│  • Streams to: stdout, JSON file, Prometheus endpoint      │
│  • In leader mode: also receives snapshots from agents     │
└────────────────────────────────────────────────────────────┘
```

### 4.1 Threading Model

- **Main thread** — orchestrator, control loop, signal handling, agent listener.
- **N WorkerCore threads** — pinned to physical cores, run Monoio runtimes. No work
  stealing, no migration, no shared mutable state on the hot path.
- **1 Aggregator thread** — wakes every aggregation interval, drains snapshot channel,
  merges histograms, writes outputs.
- **1 Prometheus thread** — only when `--prometheus` is enabled, runs an `std::net`
  HTTP listener; deliberately not on Monoio so it cannot back-pressure the hot path.

CPU pinning maps WorkerCores to **physical** cores (not SMT siblings) to avoid timer
jitter; SMT siblings of those cores are reserved (left unused) for kernel work and the
non-Monoio threads. This is configurable; the default is auto-detect via
`core_affinity` + `hwloc`-style discovery.

### 4.2 Process Modes

| Mode | Workers | Aggregator | Leader uplink | Agent listener |
|---|---|---|---|---|
| `solo` | yes | yes | — | — |
| `--leader` | optional (`--leader-also-runs-load`) | yes | — | yes |
| `--agent` | yes | local + uplink to leader | yes | — |

### 4.3 Hot Path

Per request, on a WorkerCore:

1. `TokenBucket::acquire().await` — bounded sleep iff over budget.
2. Scenario sample — `WeightedAlias::sample(&mut rng)`, O(1), no alloc.
3. `ConnPool::checkout(authority)` — pop from `VecDeque<Connection>` or open new.
4. Serialize request into pre-allocated thread-local `Vec<u8>` (cleared, not freed).
5. `stream.write_all(buf).await` — owned buffer, returned via `BufResult`.
6. `stream.read(buf).await` — owned buffer.
7. Parse status + headers (httparse, zero-copy into the same buf).
8. `Histogram::record_correct(service_time_us, expected_interval_us)`.
9. `ConnPool::release(conn)` — push back if keep-alive, else close.

**Invariants on the hot path**: zero heap allocations, zero atomics, zero locks, zero
syscalls except those issued via io_uring.

---

## 5. Runtime Layer

### 5.1 Monoio Configuration

```rust
use monoio::{RuntimeBuilder, IoUringDriver};

fn spawn_worker(cpu_id: usize, shared: Arc<SharedState>) -> JoinHandle<Result<()>> {
    std::thread::Builder::new()
        .name(format!("barrage-worker-{cpu_id}"))
        .spawn(move || {
            core_affinity::set_for_current(core_affinity::CoreId { id: cpu_id });

            let mut rt = RuntimeBuilder::<IoUringDriver>::new()
                .enable_timer()
                .with_entries(8192)        // io_uring SQ depth
                .build()
                .map_err(BarrageError::Runtime)?;

            rt.block_on(async move {
                WorkerCore::new(cpu_id, shared).run().await
            })
        })
        .expect("spawn worker")
}
```

**SQ depth 8192**: chosen so a single core can have ≈4× its target concurrent in-flight
ops without blocking on `SQ_FULL`. Tuned by `--io-uring-entries`.

### 5.2 Cancellation Safety

> **Correction from rev. 1.** The previous draft referenced a `monoio::io::Canceller`
> type and a `cancelable_*` op family that are **not part of Monoio's public API**. The
> correct primitive is `monoio::time::timeout`, which is itself cancellation-safe and
> internally cancels the inner io_uring SQE on elapse.

**Rule**: every I/O with a deadline goes through `timed`:

```rust
use monoio::time::{timeout, Duration};
use std::future::Future;

pub async fn timed<F, T>(deadline: Duration, fut: F) -> Result<T, TimeoutError>
where
    F: Future<Output = std::io::Result<T>>,
{
    match timeout(deadline, fut).await {
        Ok(Ok(v))  => Ok(v),
        Ok(Err(e)) => Err(TimeoutError::Io(e)),
        Err(_)     => Err(TimeoutError::Elapsed),
    }
}
```

**Never combine raw `monoio::select!` with TCP I/O for timeouts.** The owned-buffer
contract means the buffer must be returned via `BufResult` even on cancel; `timeout`
handles this correctly, ad-hoc `select!` does not.

A clippy lint (`barrage::raw_select_on_io`) flags `select!` arms that contain
`TcpStream::{read,write,write_all,connect}` calls.

### 5.3 Owned-Buffer I/O Pattern

Monoio's `AsyncReadRent` / `AsyncWriteRent` traits take ownership of buffers and return
them via `BufResult<T, B> = (Result<T>, B)`. All barrage code uses **per-VUser scratch
buffers** that round-trip through the I/O calls and are recycled, never freed:

```rust
// Each VUser owns:
struct VUserBufs {
    req: Vec<u8>,   // request serialization scratch
    resp: Vec<u8>,  // response read scratch
}

// On request:
self.bufs.req.clear();
serialize_request(&mut self.bufs.req, &req);
let (res, mut req_buf) = stream.write_all(std::mem::take(&mut self.bufs.req)).await;
self.bufs.req = req_buf;            // return ownership
res?;
// similar for read
```

`std::mem::take` is the idiomatic Monoio pattern: hand the buffer to the I/O op, get it
back from `BufResult`. The temporary `Vec::default()` left behind is empty — no alloc.

### 5.4 File-Descriptor Budget

Each open connection consumes one fd. With C concurrent connections per WorkerCore × N
cores, total fds = C × N + slack (epoll, io_uring, log files, eventfd ≈ 64).

barrage **prints a startup warning** if `RLIMIT_NOFILE` is below
`expected_connections × 1.25 + 64`, and refuses to start (overridable with
`--allow-low-fd-limit`) if it is below `expected_connections × 1.05`.

Recommended:

```bash
ulimit -n 1048576           # or systemd LimitNOFILE
sysctl -w net.ipv4.ip_local_port_range="1024 65535"
sysctl -w net.ipv4.tcp_tw_reuse=1
```

### 5.5 Memory Budget per WorkerCore

Reference budget (1000 VUsers / core, 6 connections / authority, 1 authority):

| Component | Bytes | Notes |
|---|---|---|
| HDR histogram (1 µs–60 s, 3 sf) | ~200 KiB | per phase × per scenario |
| Connection pool | 6 × ~32 KiB | TLS + read/write buffers |
| VUser scratch (req+resp) | 1000 × 16 KiB | growable up to body limit |
| Lua VM (incl. stdlib) | ~600 KiB | mlua + mlua-stdlib |
| Lua coroutine | 1000 × ~8 KiB | per VUser |
| **Total** | **~25 MiB** | |

Scaling: with K phases × S scenarios, histograms grow to K × S × 200 KiB. Cap at 64
phase-scenario combinations per core; beyond that, the validator forces a coarser grouping.

---

## 6. Scenario Engine

### 6.1 Two-Surface Design

```
┌─────────────────────┐    ┌─────────────────────────────────┐
│    YAML scenario    │    │         Lua scenario             │
│  • Static config    │    │  • Full programmatic control     │
│  • No logic         │    │  • Custom auth, signing          │
│  • 80% of cases     │    │  • Dynamic payloads              │
│  • Validated at     │    │  • Stateful VUsers               │
│    startup          │    │  • Access to response bodies     │
└──────────┬──────────┘    └───────────────┬─────────────────┘
           │                               │
           ▼                               ▼
       YamlPlan                       LuaPlan (script src)
           │                               │
           └──────────────┬────────────────┘
                          ▼
                     ScenarioPlan
                  (canonical, Send + Sync, Arc-shared)
```

YAML compiles eagerly to `ScenarioPlan`. Lua does not — the script is compiled per
WorkerCore at startup (each VM gets its own bytecode), and `ScenarioPlan::Lua`
references the source bytes. The plan exposes the same execution interface to
`vuser_loop` regardless of source.

### 6.2 YAML Schema (v1)

```yaml
schema_version: 1
name: "API load test"
target: "https://api.example.com"

# Optional global defaults; can be overridden per scenario
defaults:
  http:
    version: "1.1"            # "1.1" | "2" | "auto" (ALPN)
    keep_alive: true
    timeout_ms: 30000
    max_response_bytes: 10485760
  tls:
    verify: true
    ca_cert: null             # path to CA bundle, optional
    sni: null                 # override SNI, optional
  dns:
    cache_ttl_ms: 60000
    resolver: "system"        # "system" | "<ip>:53"

load:
  warmup_s: 5                  # excluded from final stats
  arrival_mode: "constant"    # "constant" | "poisson" | "closed"
  workers: "auto"              # "auto" | integer
  vusers: "auto"               # used in closed mode; auto = Little's-Law sized
  stages:
    - name: ramp_up
      duration: "30s"
      from_rps: 0
      to_rps: 100
      easing: "linear"         # "linear" | "step" | "exp"
    - name: steady
      duration: "60s"
      rps: 100
    - name: ramp_down
      duration: "15s"
      from_rps: 100
      to_rps: 0

scenarios:
  - name: "get-items"
    weight: 70
    method: GET
    path: "/api/v1/items"
    headers:
      Authorization: "Bearer ${env.API_TOKEN}"
      Accept: "application/json"
    think_time_ms: { min: 0, max: 0 }   # closed-mode only; ignored in open
    checks:
      - { kind: status, eq: 200 }
      - { kind: latency_ms, lt: 500 }
      - { kind: header, name: "x-api-version", eq: "1" }

  - name: "create-item"
    weight: 30
    method: POST
    path: "/api/v1/items"
    headers:
      Content-Type: "application/json"
      Authorization: "Bearer ${env.API_TOKEN}"
    body:
      kind: inline             # "inline" | "file" | "template"
      content: '{"name":"test-item","value":42}'
    checks:
      - { kind: status, eq: 201 }

output:
  summary: true
  json: { path: "./results.json", include_histograms: true }
  prometheus: null             # or "0.0.0.0:9090"
  log_level: "info"
```

**Variable interpolation**: `${env.NAME}` only. No conditionals, no loops. If you need
those, use Lua. Interpolation is performed at startup; missing vars are a hard error
unless the var has a `${env.NAME:-default}` fallback.

**Weight distribution**: weights are normalised at startup into a Walker's-alias
sampler; a per-core seeded `SmallRng` makes each draw O(1) and reproducible from a
configured seed.

**Schema validation**: the YAML is parsed via `serde_yaml`, then a second pass
(`barrage_scenario::validate`) enforces cross-field invariants:
- arrival_mode `closed` forbids `rps` / `from_rps` / `to_rps`,
- arrival_mode `constant`/`poisson` forbids `vusers: <fixed>` *unless* paired with a
  rate schedule (in which case it caps fan-out),
- stage durations parse as humantime (`30s`, `2m`, `1h30m`),
- `weight` ≥ 1 and ≤ 10000 (so the alias table stays small).

### 6.3 Lua Scripting

**One Lua VM per WorkerCore.** Each `mlua::Lua` is `!Send` by default; we keep it that
way (no `send` feature) so it lives entirely on the local Monoio executor. The
`async` and `lua54` features are required.

#### 6.3.1 VM Lifecycle

```
WorkerCore startup
  ▸ create Lua VM (mlua::Lua::new())
  ▸ register barrage stdlib (http.*, metrics.*, barrage.*, json, log)
  ▸ load + execute user script (defines setup / default / teardown globals)
  ▸ if defined, await setup()
  ▸ for each VUser: create coroutine from `default`
  ▸ loop: rate gate → resume coroutine → record latency
  ▸ on shutdown: await teardown() if defined
  ▸ drop VM
```

A coroutine that `error()`s is logged at `warn` and respawned on the next iteration
(the VUser is not killed — load testing prefers continuity).

#### 6.3.2 Lua API Surface (stable contract)

```lua
-- HTTP (bound to current VUser's connection pool)
local res = http.get(url, {
    headers = { ["Authorization"] = "Bearer " .. token },
    timeout_ms = 5000,
})
-- res.status, res.headers, res.latency_ms
-- res:body() -> string  (lazy; allocates only on call)
-- res:json() -> table   (lazy)

http.post(url, { headers = {...}, body = "..." })
http.request({ method = "PATCH", url = url, body = ... })

-- Checks: failures counted, do NOT abort the VUser
check(res.status == 200, "status_ok")
check(res.latency_ms < 500, "latency_ok")

-- Custom metrics (registered lazily, freed on test end)
metrics.counter("cache_hits"):add(1)
metrics.histogram("payload_bytes"):record(#res:body())
metrics.gauge("queue_depth"):set(42)

-- Per-core shared store (not across cores; for read-heavy config)
local store = barrage.local_store()
store:set("token", t)
local t = store:get("token")     -- nil if missing

-- Control flow
barrage.sleep(100)                       -- ms; yields to other VUsers
barrage.think_time(50, 200)              -- ms range; uniform random
barrage.iteration()                      -- monotonic counter for this VUser
barrage.vuser_id()                       -- unique within core
barrage.core_id()                        -- 0 .. N-1

-- Environment / config
local base = barrage.env("BASE_URL")     -- nil if unset
local cfg  = barrage.config("path.dot.notation")

-- JSON
local t = json.decode(s)
local s = json.encode(t)

-- Logging (rate-limited: warn+ unbounded, info ≤ 100/s/core, debug ≤ 10/s/core)
log.info("hello")
log.warn("uh oh: %s", reason)
log.error("fatal: " .. err)
```

#### 6.3.3 Lifecycle Hooks

```lua
-- Per WorkerCore, before load. Run sequentially across cores by default
-- (set defaults.lua.setup_parallel = true to run in parallel).
function setup()
    local res = http.post(barrage.env("BASE_URL") .. "/auth", {
        body = json.encode({ user = "test", pass = "test" }),
    })
    assert(res.status == 200, "auth failed")
    barrage.local_store():set("token", json.decode(res:body()).token)
end

function default()
    local token = barrage.local_store():get("token")
    local res = http.get(barrage.env("BASE_URL") .. "/api/items", {
        headers = { ["Authorization"] = "Bearer " .. token },
    })
    check(res.status == 200, "items_ok")
    barrage.think_time(100, 300)         -- closed-mode only; no-op in open
end

function teardown()
    log.info("worker %d done", barrage.core_id())
end
```

> **Decision** (resolves rev. 1 open question #2): `setup()` is **per-core, sequential
> across cores by default**. Running once globally requires distributed coordination we
> avoid for v1. Parallel-per-core is opt-in for users who can stomach a brief
> auth-endpoint spike.

#### 6.3.4 Lua ↔ Rust Async Boundary

`http.get` (and friends) are registered via `Lua::create_async_function`. mlua's async
support pumps a `Future` through the Lua coroutine, suspending the coroutine (not the
thread) on `.await` points. The Monoio executor remains free to drive other VUsers'
coroutines.

```rust
let http_tbl = lua.create_table()?;
http_tbl.set("get", lua.create_async_function(
    |lua, (url, opts): (String, Option<Table>)| async move {
        let req = build_request_from_lua(&lua, Method::GET, url, opts)?;
        let resp = HTTP_CLIENT.with(|c| c.borrow_mut().execute(req)).await
            .map_err(into_lua_err)?;
        response_to_lua_userdata(&lua, resp)
    },
)?)?;
lua.globals().set("http", http_tbl)?;
```

`HTTP_CLIENT` is a `thread_local!` `RefCell` because mlua's async functions run on the
local Monoio executor — single-threaded, no `Send` requirement, no `Mutex`.

### 6.4 Internal `ScenarioPlan`

```rust
#[derive(Clone)]                // Arc-cloned across threads
pub struct ScenarioPlan {
    pub name: String,
    pub target: Authority,
    pub defaults: HttpDefaults,
    pub load: LoadProfile,
    pub source: ScenarioSource,
    pub seed: u64,
}

pub enum ScenarioSource {
    Yaml(Arc<YamlPlan>),         // pre-compiled, zero-cost dispatch on hot path
    Lua  { script: Arc<str> },   // each WorkerCore compiles bytecode locally
}
```

`ScenarioPlan` is `Arc`-shared between threads. After construction it is immutable —
phase changes flow over the control channel as `ControlMsg::EnterPhase { idx, rps }`
rather than mutations to the plan.

### 6.5 Validation Pipeline

```
YAML text or Lua source
     │
     ▼  serde_yaml::from_str / mlua compile-only
parse stage
     │
     ▼  cross-field invariants (arrival_mode, durations, weights)
schema-validation stage
     │
     ▼  resolve env vars, parse durations, normalise weights
binding stage
     │
     ▼  for Lua: typecheck stdlib calls via static analyzer (best-effort)
     ▼  for YAML: pre-build alias table, compile header templates
prepare stage
     │
     ▼  ScenarioPlan
```

Errors at any stage produce a single human-readable diagnostic with file/line and a
hint, *not* a Rust panic. CLI exit code 2 = config error, 3 = runtime error.

---

## 7. Connection Management

### 7.1 Per-Core Connection Pool *(revised; was per-VUser)*

> **Correction from rev. 1.** A per-VUser pool wastes connections (1000 VUsers × 6
> conns = 6000 connections per core) and breaks server-side per-IP caps. The pool is
> now **per-core, keyed by Authority**, and connections are checked out / in around
> each request.

```rust
pub struct ConnPool {
    by_authority: HashMap<Authority, AuthorityPool>,
    cfg: PoolCfg,
}

struct AuthorityPool {
    idle: VecDeque<Connection>,
    in_use: usize,
    waiters: VecDeque<oneshot::Sender<Connection>>,
}

pub struct PoolCfg {
    pub max_idle_per_authority: usize,    // default 16
    pub max_open_per_authority: usize,    // default 256
    pub idle_timeout: Duration,           // default 60 s
    pub connect_timeout: Duration,        // default 10 s
}
```

Pool is `Rc<RefCell<ConnPool>>`. The borrow is **released before every `.await`**;
this is enforced by review and a clippy lint that flags `RefMut` held across `.await`.

**Concurrency contract** (single-thread):
1. `pool.borrow_mut().try_checkout(authority)` — returns `Option<Connection>`.
2. If `None` and `in_use < max_open`: drop borrow, await connect, reborrow, increment.
3. If `None` and `in_use >= max_open`: enqueue a `oneshot::Sender`, drop borrow,
   await on receiver (the next return triggers it).
4. On `release`: pop the next waiter (if any) and hand the connection over directly,
   bypassing the idle queue.

This is the right shape because Monoio is single-threaded per core: there is **no
contention**, only borrow-discipline. Locking-free by construction.

#### 7.1.1 Optional VUser-Affinity (stateful workloads)

For session-bound workloads (sticky cookies, server-affinity tokens), a VUser may
request `barrage.connection_affinity(true)` in Lua, in which case its connection is
detached from the pool and held for the VUser's lifetime. YAML supports this via
`scenarios[i].connection_affinity: true`.

### 7.2 DNS Resolution

- System resolver via `hickory-resolver` (formerly `trust-dns-resolver`), driven on a
  dedicated Monoio task per WorkerCore.
- Result is cached for `dns.cache_ttl_ms` (default 60 s).
- Multiple A/AAAA records: round-robin per VUser; preference configurable
  (`dns.prefer: "v4" | "v6" | "auto"`).
- Resolution failures are counted under error category `dns` and the VUser sleeps
  `min(2 ^ attempt, 30) s` before retrying.

> **Why not glibc resolver only?** glibc's `getaddrinfo` blocks the calling thread.
> On a Monoio thread that would stall the entire WorkerCore. `hickory-resolver` runs
> over UDP on the io_uring event loop.

### 7.3 HTTP/1.1

Built on `monoio::net::TcpStream` (+ `monoio_rustls::TlsStream` when TLS).

Pipeline:

```
TcpStream  →  [TlsStream (optional)]  →  H1Connection
                                          │
                                          ├─ write_request(req):
                                          │    serialize headers + body
                                          │    into a thread-local Vec<u8>,
                                          │    stream.write_all(buf).await
                                          │
                                          ├─ read_response(into &mut resp_buf):
                                          │    incremental read, httparse for headers,
                                          │    Content-Length OR Transfer-Encoding:chunked
                                          │
                                          └─ keep_alive():  Connection header check
```

**Pipelining is disabled** in v1: requests on the same connection are serial. This
matches `wrk` and avoids complexity (HoL blocking on broken servers). Multiplexing is
the job of HTTP/2.

### 7.4 HTTP/2

> **Decision (ADR-2, revised).** Implement a **subset H2 client** in-house, but reuse
> `hpack` (mlalic) for both encoder *and* decoder. Rev. 1 proposed writing the decoder
> from scratch; that is unjustified work — `hpack` already implements RFC 7541 and is
> battle-tested. We keep H2 framing, flow control, and stream FSM in-house because
> the `h2` crate's `tokio::io` traits force a `monoio-compat` shim that adds a copy
> per read/write — **measurable in our microbenchmarks** (≈8% throughput loss at
> 60k req/s/core). See ADR-2 for the full trade-off.

**v1 scope:**
- Frames: SETTINGS, PING, WINDOW_UPDATE, RST_STREAM, HEADERS, DATA, GOAWAY.
- HPACK: `hpack::Encoder` and `hpack::Decoder` (per-connection state).
- Flow control: connection + stream windows.
- Server push: PUSH_PROMISE acknowledged with RST_STREAM (REFUSED_STREAM); push not
  consumed.
- Settings honoured: SETTINGS_INITIAL_WINDOW_SIZE, SETTINGS_MAX_CONCURRENT_STREAMS,
  SETTINGS_MAX_FRAME_SIZE, SETTINGS_HEADER_TABLE_SIZE.
- GOAWAY: stop opening new streams, drain in-flight, then close.
- Continuation frames: parsed; emitted only if a header block exceeds MAX_FRAME_SIZE.

**v1 non-scope:**
- Server-side anything.
- ALTSVC, ORIGIN frames.
- Trailers (parsed, ignored).

**H2Connection architecture:**

```
H2Connection {
    transport: TlsStream<TcpStream>,    // owned

    // Two local tasks; both !Send, both on this WorkerCore's runtime
    frame_reader: spawn_local task,     // reads, parses, routes
    frame_writer: spawn_local task,     // serializes, writes

    streams: HashMap<StreamId, StreamState>,
    next_stream_id: u32,                // odd numbers, client-initiated
    conn_recv_window: i32,              // server-to-us
    conn_send_window: i32,              // us-to-server (managed via WINDOW_UPDATE)

    settings: ServerSettings,
    goaway: Option<u32>,                // last_stream_id from server
}

StreamState {
    response_tx: local_channel::Sender<StreamEvent>,
    recv_window: i32,
    send_window: i32,
    state: StreamFsm,                   // Idle, Open, HalfClosed{Local,Remote}, Closed
}
```

**Request flow:**

1. `H2Connection::send_request(req)`:
   1. Allocate `stream_id = self.next_stream_id; self.next_stream_id += 2`.
   2. Initialise `StreamState` with current windows from settings; insert in map.
   3. HPACK-encode headers, fragment if > MAX_FRAME_SIZE (CONTINUATION frames).
   4. Send HEADERS (END_HEADERS, possibly END_STREAM) to writer.
   5. If body: send DATA frames respecting both windows; send WINDOW_UPDATE if needed.
   6. Await `StreamEvent::Response` on the per-stream channel.
2. `frame_reader`:
   - Reads, parses, routes by stream_id.
   - HEADERS → decode HPACK → `StreamEvent::Response` to channel.
   - DATA → `StreamEvent::Data(bytes, end_stream)`. Update `conn_recv_window` and
     stream window; if either falls below `WINDOW_LOW` (default 64 KiB), send a
     WINDOW_UPDATE.
   - RST_STREAM → `StreamEvent::Reset(error_code)`.
   - GOAWAY → set `self.goaway` and propagate to all open streams as Reset.

**HPACK dynamic table** is per-connection. The decoder honours
SETTINGS_HEADER_TABLE_SIZE updates by issuing the corresponding "table size update"
in the next encoded block.

### 7.5 TLS

`monoio-rustls` integration. Configuration:

```rust
let mut tls = ClientConfig::builder()
    .with_safe_defaults()
    .with_root_certificates(root_store)
    .with_no_client_auth();

tls.alpn_protocols = match http_version {
    HttpVersion::Http1Only => vec![b"http/1.1".to_vec()],
    HttpVersion::Http2Only => vec![b"h2".to_vec()],
    HttpVersion::Auto      => vec![b"h2".to_vec(), b"http/1.1".to_vec()],
};

// Session resumption is critical for high-conn-rate tests
tls.resumption = Resumption::in_memory_sessions(2048);
```

**Session resumption** matters: TLS handshake is dominated by RTT and crypto, both
expensive. With resumption, reconnects after pool churn skip the full handshake.

**Certificate verification**: on by default. `tls.verify: false` is allowed but
prints a `warn`-level message at startup.

---

## 8. Rate Control

### 8.1 Per-Core Token Bucket

Each WorkerCore has its own bucket. The orchestrator divides global RPS by the number
of WorkerCores at each phase transition.

```rust
pub struct TokenBucket {
    tokens: f64,
    max_tokens: f64,           // burst = max(1.0, rps * burst_factor)
    refill_per_ns: f64,        // tokens per nanosecond
    last_refill_ns: u64,       // monotonic ns since process start
}

impl TokenBucket {
    pub async fn acquire(&mut self) -> AcquireOutcome {
        self.refill();
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return AcquireOutcome::Immediate { intended_at: now_ns() };
        }
        let need = 1.0 - self.tokens;
        let wait_ns = (need / self.refill_per_ns).ceil() as u64;
        let intended_at = self.last_refill_ns + wait_ns;
        monoio::time::sleep(Duration::from_nanos(wait_ns)).await;
        self.tokens = 0.0;
        AcquireOutcome::Slept { intended_at }
    }

    fn refill(&mut self) {
        let now = now_ns();
        let elapsed = (now.saturating_sub(self.last_refill_ns)) as f64;
        self.tokens = (self.tokens + elapsed * self.refill_per_ns).min(self.max_tokens);
        self.last_refill_ns = now;
    }
}
```

**Precision notes:**
- `f64` mantissa is 53 bits ≈ 9e15. With ns resolution, the bucket is precise for tests
  up to ~104 days continuous run — fine.
- `now_ns()` is `std::time::Instant::now()` cached as `u64` ns since process start. On
  Linux this is `clock_gettime(CLOCK_MONOTONIC)` via VDSO, no syscall.

### 8.2 Coordinated-Omission-Aware Scheduling

`AcquireOutcome::intended_at` is the **scheduled dispatch time**, not the time the
bucket actually released the VUser. The VUser carries `intended_at` through the
request lifecycle and uses it as the start of `intended_latency`. See §10.2.

Effective `expected_interval_ns` for HDR's `record_correct` is
`1_000_000_000 / current_rps` per WorkerCore.

### 8.3 Arrival Modes

| Mode | Bucket | Expected Interval | Notes |
|---|---|---|---|
| `constant` | refill = rps / 1e9 / cores | 1e9 / rps | Token bucket as above |
| `poisson` | inter-arrival = `-ln(U) / rate` | 1e9 / mean_rps | `U ~ Uniform(0,1)` per draw, seeded per core |
| `closed` | n/a | not used (no CO) | Bucket disabled; VUsers loop freely |

For `poisson`, mean RPS over a long enough window converges to the configured target;
the variance is intentional.

### 8.4 Phase Transitions

Orchestrator drives phases over a control channel:

```rust
let interval = Duration::from_millis(100);
let mut tick = monoio::time::interval(interval);
loop {
    tick.tick().await;
    let elapsed = phase.start.elapsed();
    let new_rps = match phase.easing {
        Easing::Linear => lerp(phase.from, phase.to, elapsed, phase.duration),
        Easing::Step   => if elapsed >= phase.duration { phase.to } else { phase.from },
        Easing::Exp    => exp_curve(phase.from, phase.to, elapsed, phase.duration),
    };
    let per_core = new_rps as f64 / cores as f64;
    for w in &workers { w.control.send(ControlMsg::SetRate(per_core))?; }
    if elapsed >= phase.duration { break; }
}
```

Phase transitions emit a control event in the metrics stream so the aggregator can
**bucket histograms by phase** (§10.3).

### 8.5 VUser Sizing

VUser count is independent of RPS. In open mode, the orchestrator uses Little's Law
with a moving estimate of p99 latency:

```
required_vusers ≈ ceil(rps * p99_latency_s * 1.5)
```

- Initial estimate: `p99_latency_s = max(1, configured_timeout_s / 4)`.
- Updated every aggregation cycle from observed p99.
- Spawn / despawn happens at most every 2 s and bounded by ±20% of current count.

---

## 9. Virtual Users

### 9.1 Lifecycle

```
spawn:
  - allocate VUserContext { core_id, vuser_id, lua_coroutine | yaml_iterator,
                            scratch buffers, rng }
  - register with WorkerCore (count++)
  - monoio::spawn_local(vuser_loop(ctx))

vuser_loop:
  loop until shutdown:
    AcquireOutcome { intended_at } = rate_gate.acquire().await   // open mode
    or                                                            // closed mode
      no rate gate; loop runs as fast as possible
    iter = ctx.next_iteration()
      ▸ Lua: coroutine resume
      ▸ YAML: alias-sample scenario, build req, execute
    record latencies (service_time, intended_at → see §10)
    record checks
    record errors
    if closed mode: barrage.think_time(...) is honoured

despawn (graceful):
  - shutdown signal flips ctx.shutdown
  - vuser_loop exits at next iteration boundary (does NOT abort in-flight req)

despawn (hard, only on test stop after grace):
  - send Cancel to per-stream channel (H2) or close TcpStream (H1)
  - drop coroutine; Lua VM may log a warning if it had pending finalisers
```

### 9.2 Ramp-Down Handling

On entering a ramp-down stage:
- Rate decreases per phase schedule; no VUser is killed mid-iteration.
- Despawn is gated: VUsers exit only on iteration boundary.
- After phase ends, a **drain window** (default 5 s) lets in-flight requests complete.
- Drain-window tail is recorded but **not** included in steady-state p99 by default;
  it appears in the JSON output under `phase: drain`.

### 9.3 Send-ness

VUsers are non-`Send` because they hold:
- the per-core Lua VM ref (or `Rc` to YAML scenario),
- `Rc<RefCell<TokenBucket>>`,
- `Rc<RefCell<ConnPool>>`.

This is exactly the design intent of Monoio's local executor; nothing migrates.

---

## 10. Metrics

### 10.1 HDR Histograms

Range 1 µs – 60 s, 3 sig. fig. → ~50 KiB per histogram.

Per WorkerCore, we maintain a histogram **per (phase, scenario)** plus an aggregate:

```rust
thread_local! {
    static METRICS: RefCell<CoreMetrics> = RefCell::new(CoreMetrics::new());
}

pub struct CoreMetrics {
    // (phase_idx, scenario_idx) -> hist
    pub latency_us:        FxHashMap<(u16, u16), Histogram<u64>>,
    pub service_time_us:   FxHashMap<(u16, u16), Histogram<u64>>,
    pub request_count:     FxHashMap<(u16, u16), u64>,
    pub error_count:       FxHashMap<(u16, u16, ErrorCategory), u64>,
    pub checks_passed:     FxHashMap<(u16, u16, CheckId), u64>,
    pub checks_failed:     FxHashMap<(u16, u16, CheckId), u64>,
    pub bytes_sent:        u64,
    pub bytes_received:    u64,
    pub custom:            FxHashMap<MetricId, CustomMetric>,
}
```

`u16` indices, not `String`s, on the hot path: scenario and phase names are interned at
startup. The hashmap lookup is FxHash, no allocation. The maps grow only at config-load
time.

### 10.2 Coordinated-Omission Recording

```rust
let intended_us = (response_received_ns - intended_at_ns) / 1_000;
let service_us  = (response_received_ns - sent_ns)        / 1_000;

let expected_interval_us = current_expected_interval_us(phase);

// Open mode: corrects p99 for omitted requests
service_time_us.record(service_us)?;                                   // raw
latency_us.record_correct(intended_us, expected_interval_us)?;         // corrected

// Closed mode: only service_time, no correction
```

The aggregate `latency_us` is what we report as p50/p99/etc. In closed mode, we report
service-time directly (no CO to correct).

### 10.3 Per-Phase Bucketing

Histograms are keyed by phase index. The aggregator emits **per-phase summaries** so a
ramp-up's higher-latency tail does not contaminate the steady-state p99. The terminal
output and JSON output both expose:

- per-phase p50/p99/p999/max
- aggregate over the *steady* phases only (excludes warm-up, ramp, drain)
- aggregate over all phases (for completeness)

### 10.4 Atomic Snapshots

The aggregator wakes every 1 s and sends `ControlMsg::SnapshotRequest` to every
WorkerCore. The WorkerCore handles it on the next scheduler tick:

```rust
fn handle_snapshot(&mut self, reply: oneshot::Sender<CoreSnapshot>) {
    let snap = METRICS.with(|m| {
        let mut m = m.borrow_mut();
        let snap = m.clone_for_snapshot();   // structural clone of histograms
        m.reset_in_place();                  // sets counts to 0, not free/realloc
        snap
    });
    let _ = reply.send(snap);
}
```

`reset_in_place()` is the key trick: `Histogram::reset()` zeros the buckets without
freeing the backing memory. Combined with cloning before reset, the snapshot is
**atomic from the recorder's perspective** — between two records, the histogram is
either fully snapshotted-and-reset or not; never half-modified.

### 10.5 Aggregation

Aggregator merges with `Histogram::add` (lossless additive merge):

```rust
fn merge(snapshots: &[CoreSnapshot]) -> AggregateSnapshot {
    let mut agg = AggregateSnapshot::new();
    for s in snapshots {
        for (k, h) in &s.latency_us {
            agg.latency_us.entry(*k).or_insert_with(Histogram::default).add(h)?;
        }
        // ... same for other histograms; counters summed
    }
    agg
}
```

In distributed mode the leader receives `CoreSnapshot`s already merged-per-agent and
performs the same operation across agents.

### 10.6 Output: Live Terminal

Printed to **stderr** every 1 s (configurable):

```
[ 15s / 90s | steady ] RPS: 9847 | p50:  4.2 ms | p95: 12.1 ms | p99: 34.7 ms | err: 0.02%
```

`steady` is the active phase name. Coloured if stderr is a TTY.

### 10.7 Output: Final Summary

```
=== barrage results ===

Run:         test-2026-05-05T14-23-11Z
Duration:    90.0 s  (warmup 5 s + load 85 s)
Workers:     8 cores

Requests:    892 341 total | 891 892 ok | 449 errors (0.05%)
Throughput:  9 915 req/s

Latency (CO-corrected, steady phase):
  p50:        4.1 ms
  p75:        6.8 ms
  p90:       10.2 ms
  p95:       13.7 ms
  p99:       38.4 ms
  p999:      91.2 ms
  max:      204.1 ms

Service time (raw, steady phase):
  p50:        3.9 ms
  p99:       28.1 ms

Checks:
  status_ok    OK   891 892 / 891 892 (100.0%)
  latency_ok   FAIL 874 231 / 891 892  (97.9%)

Errors by category:
  timeout                 312
  connection_reset         89
  tls_handshake            48

Scenarios:
  get-items     (70%)  624 892 req | p99 31.2 ms | err 0.01%
  create-item   (30%)  267 000 req | p99 52.1 ms | err 0.13%

Phases:
  warmup    [ 0–5 s]   excluded
  ramp_up   [5–35 s]   p99 41.2 ms
  steady    [35–95 s]  p99 38.4 ms   ← reported above
  ramp_down [95–110s]  p99 27.1 ms
  drain     [110–115s] p99 22.8 ms
```

### 10.8 Output: JSON (versioned)

```json
{
  "schema_version": "1.0.0",
  "tool":   { "name": "barrage", "version": "0.1.0", "commit": "<sha>" },
  "run":    { "id": "uuid-v4", "started_at": "RFC3339", "ended_at": "RFC3339" },
  "config": { ...full ScenarioPlan as YAML-equivalent JSON... },
  "summary": {
    "duration_s": 90.0,
    "requests_total": 892341,
    "requests_ok": 891892,
    "errors_total": 449,
    "throughput_rps": 9915.0,
    "latency_us":      { "p50": 4100, "p99": 38400, "p999": 91200, "max": 204100 },
    "service_time_us": { "p50": 3900, "p99": 28100 }
  },
  "phases": [ { "name": "warmup", "start_s": 0, "end_s": 5, "stats": { ... } }, ... ],
  "scenarios": [
    { "name": "get-items", "stats": { ... }, "checks": [ { "id": "status_ok", "passed": N, "failed": N } ] }
  ],
  "errors": { "timeout": 312, "connection_reset": 89, "tls_handshake": 48 },
  "histograms": {
    "encoding": "hdr-base64-v2-zstd",
    "overall_latency_us":      "...",
    "overall_service_time_us": "...",
    "per_phase": { "steady": { ... }, ... },
    "per_scenario": { "get-items": { ... }, ... }
  },
  "exit_code": 0
}
```

`schema_version` is semver: minor bumps add fields, major bumps break.

### 10.9 Output: Prometheus

`/metrics` on a side `std::net` thread. Metrics:

```
barrage_requests_total{scenario, phase, status} <counter>
barrage_errors_total{scenario, phase, category} <counter>
barrage_latency_seconds{scenario, phase, quantile="0.5|0.9|0.99|0.999"} <gauge, refreshed 1s>
barrage_service_time_seconds{scenario, phase, quantile="..."} <gauge>
barrage_throughput_rps{scenario, phase} <gauge>
barrage_vusers{phase} <gauge>
barrage_open_connections{authority} <gauge>
barrage_check_total{check, scenario, result="passed|failed"} <counter>
```

Labels are bounded (scenario × phase × check are interned). No unbounded label
explosion.

---

## 11. Error Taxonomy

Every failed request maps to exactly one `ErrorCategory`:

| Category | Examples | Default treatment |
|---|---|---|
| `dns` | resolve fail, timeout | error |
| `connect` | TCP refused, connect timeout | error |
| `tls_handshake` | bad cert, ALPN mismatch | error |
| `request_write` | broken pipe mid-write | error |
| `response_read` | EOF before headers, malformed | error |
| `protocol` | invalid HTTP, HPACK error, frame parse | error |
| `timeout_request` | deadline exceeded before request sent | error |
| `timeout_response` | deadline exceeded waiting for response | error |
| `http_5xx` | response status 5xx | error (configurable) |
| `http_4xx` | response status 4xx | success (configurable) |
| `body_too_large` | response body > `max_response_bytes` | error |
| `cancelled` | shutdown during in-flight | not counted |

**Configurability**:

```yaml
errors:
  count_4xx_as_error: false     # default
  count_5xx_as_error: true      # default
  count_redirect_as_error: false
```

**Check failures** are a separate axis (counted per-check, not as request errors). A
request can be counted as success and have N checks fail.

**Request status** is `Ok | Err(category) | Cancelled`. Exactly one of those, ever.

---

## 12. Distributed Mode

### 12.1 Topology

```
                ┌──────────────────────────┐
                │   barrage --leader       │
                │   (operator workstation) │
                └─────────┬────────────────┘
                          │ TLS-wrapped TCP, port 7700
            ┌─────────────┼─────────────┐
            ▼             ▼             ▼
   ┌──────────────┐ ┌──────────────┐ ┌──────────────┐
   │--agent node1 │ │--agent node2 │ │--agent node3 │
   └──────────────┘ └──────────────┘ └──────────────┘
```

Same binary, mode flag selects role. Leader does not run load by default; opt in with
`--leader-also-runs-load`.

### 12.2 Wire Protocol

Length-prefixed framing over TCP, **TLS-wrapped** (rustls, mutual auth):

```
[4 bytes BE: payload_length] [N bytes: MessagePack(Envelope)]

Envelope { version: u8, msg_id: u64, body: Message }
```

`version` starts at 1; mismatched versions abort the connection with a clear error.

Message types:

```rust
enum Message {
    AgentHello { hostname: String, cores: u32, version: String, agent_id: Uuid },
    LeaderAck  { run_id: Uuid, time_ref_ns: i64 },        // for clock skew calc
    ScenarioPush { plan: ScenarioPlan, seed_offset: u64 },
    EnterPhase { phase_idx: u16, name: String, target_rps_per_agent: f64 },
    Start, Stop, Drain,
    MetricsSnapshot { interval_start_ns: u64, interval_end_ns: u64,
                      payload: HdrCompressedB64, counters: Counters },
    AgentError { fatal: bool, message: String, backtrace: Option<String> },
    Heartbeat { agent_id: Uuid, ts_ns: u64 },
}
```

`msg_id` is monotonic per direction; replies (e.g. `LeaderAck` to `AgentHello`) carry
the request's `msg_id`. Allows pipelining without HOL.

### 12.3 Authentication & Encryption

- **TLS mandatory** on the control plane. Self-signed certificates are supported via
  `--leader-cert-pin <sha256>`.
- **Mutual TLS** preferred: `--agent-cert` + `--leader-ca`. Without mutual TLS,
  authentication falls back to a shared secret in `BARRAGE_CLUSTER_TOKEN` env var,
  passed in `AgentHello.token` and constant-time compared on the leader.
- A configuration without either is rejected at startup unless `--insecure-cluster`
  is passed (with a stern warning).

### 12.4 Time Synchronisation

Distributed phase transitions only need to be coarsely aligned. The leader's
`EnterPhase` carries a `start_at_ns_unix` timestamp; agents `sleep_until` that
moment in their local clock. With NTP-synchronised hosts (`ntpd`/`chrony`), drift
is typically ≤ 5 ms — acceptable for ramp-up alignment but explicitly insufficient
for "everyone fires at exactly the same nanosecond" (which is meaningless for HTTP
load tests anyway).

The leader rejects an agent whose initial time delta exceeds 100 ms, with a clear
"NTP not synchronised" error. PTP/quartz-precision is not required.

### 12.5 Failure Handling

| Event | Behaviour |
|---|---|
| Agent disconnect mid-test | Leader logs, redistributes RPS to remaining agents within 1 s. If `--strict`, aborts. |
| Agent reconnect | Rejected mid-test (would skew totals). |
| Leader crash | Agents continue local execution to phase end, then exit with code 4 (orphaned). |
| Heartbeat timeout (default 5 s) | Leader treats agent as disconnected. |
| Agent ScenarioPush parse error | `AgentError { fatal: true }`; leader aborts whole run unless `--continue-on-agent-error`. |

### 12.6 Load Distribution & Metrics

- Leader divides `global_rps_target` by **healthy agent count** at each phase tick.
- Agent runs an independent local Orchestrator + WorkerCores.
- For Lua: full script source is in `ScenarioPush`. Agent compiles per-core.
- `seed_offset` ensures different agents draw different scenario sequences (otherwise
  all agents would do the same thing in lockstep).
- Each agent sends a `MetricsSnapshot` every 1 s containing its already-merged-across-cores
  HDR histograms (zstd-compressed, base64). The leader merges across agents, lossless.

---

## 13. Configuration and Validation

### 13.1 Layered Config

Sources, in order of precedence (later wins):

1. Defaults compiled in.
2. `~/.config/barrage/config.yaml` (user-level).
3. `./barrage.yaml` (or path passed to `--config`).
4. `BARRAGE_*` environment variables.
5. CLI flags.

### 13.2 Validation Stages

| Stage | Errors | Examples |
|---|---|---|
| Parse | syntax | invalid YAML, unrecognised key (in strict mode) |
| Schema | structural | missing required field, wrong type |
| Semantic | cross-field | closed mode + rps schedule, weight 0, duration negative |
| Resolution | env, files | `${env.X}` undefined, ca_cert path missing |
| Runtime-warm | env-bound | DNS fails for target, TLS verify fails on warm-up |

Errors at any stage produce one human diagnostic with file/line + hint, never a panic.

### 13.3 CLI

```
USAGE:
  barrage <SUBCOMMAND>

SUBCOMMANDS:
  run            run a scenario (default if a yaml/lua path is given)
  validate       parse + validate config, print resolved plan, exit 0/2
  agent          run as agent
  leader         run as leader
  doctor         system check (ulimits, kernel, time sync)
  bench          run built-in self-benchmarks (CI gate)
  version

FLAGS (run):
  --config PATH | path to YAML or .lua  (positional ok)
  --override KEY=VALUE  (repeated)
  --duration 60s
  --rps 1000
  --vusers 100
  --workers auto|N
  --warmup 5s
  --output FORMAT       (terminal,json:path,prom:addr)  (repeated)
  --tag KEY=VALUE       (added to JSON metadata)        (repeated)
  --seed 0xDEADBEEF
  --strict              (any agent failure aborts run)
  --check               (exit 1 if any check failed; default exit 0 unless test errored)

EXIT CODES:
  0  success (or test had errors but no run-level failure)
  1  --check set and at least one check failed
  2  config error
  3  runtime error (cannot start, agent unreachable in --strict, etc.)
  4  orphaned (agent only; leader disappeared)
```

---

## 14. Output Schemas — Stability

| Output | Stability | Versioning |
|---|---|---|
| Terminal summary | best-effort, formatting may change | none |
| JSON | semver-versioned | `schema_version` field, breaking ⇒ major |
| Prometheus | semver-versioned by metric name | metric name = `barrage_*`; renames bump major |
| HDR histogram dump | lossless; compatible with `hdr-plot` and HdrHistogram tooling | encoding string |

JSON consumers should validate `schema_version`'s major. The HDR encoding includes its
own version byte; tooling parses it directly.

---

## 15. Performance Budget

### 15.1 Hot-Path Allocation Budget

After warm-up, **zero heap allocations per request** on the hot path. Verified by
`heaptrack` integration in benchmark CI (failure threshold: ≥ 1 alloc/req).

Allowed scratch: thread-local `Vec<u8>` for request/response buffers, cleared not
freed. Allowed pool: `VecDeque<Connection>`, growable.

### 15.2 Per-Operation Cycle Budget

Reference, cycle counts on a recent x86-64 (`Histogram::record_correct` at hot p50):

| Op | Target | Source |
|---|---|---|
| Token bucket acquire (immediate) | ≤ 30 ns | `criterion` bench |
| Scenario sample (alias method) | ≤ 8 ns | `criterion` bench |
| Conn pool checkout (idle hit) | ≤ 25 ns | borrow + pop |
| HTTP/1.1 request serialise (1 KiB) | ≤ 200 ns | format + write |
| HDR record_correct | ≤ 30 ns | hdrhistogram-rs |
| HPACK encode (typical hdr block) | ≤ 500 ns | `hpack` crate |

These are budgets; failures regress CI.

### 15.3 Throughput Math

Per-core ceiling (HTTP/1.1, single conn, no body parse):

```
budget = 1 / (token_acquire + scen_sample + pool_co + serialise + write + read + parse + record + pool_in)
       ≈ 1 / (30 + 8 + 25 + 200 + io + io + 100 + 30 + 25) ns
       ≈ 1 / (~5 µs incl. io)   →   ~200k req/s ceiling
```

Target 100k req/s leaves comfortable headroom for unusual scenarios (large headers,
Lua callbacks). HTTP/2 ceiling lower because of HPACK and frame overhead.

---

## 16. Project Structure

```
barrage/
├── Cargo.toml                 # workspace
├── Cargo.lock
├── rust-toolchain.toml        # pinned stable
│
├── crates/
│   ├── barrage-core/          # runtime, VUser, WorkerCore, scheduler
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── worker.rs      # WorkerCore
│   │       ├── vuser.rs       # VUser loop
│   │       ├── rate.rs        # TokenBucket, Poisson
│   │       ├── timed.rs       # cancellation-safe timeout wrapper
│   │       └── shutdown.rs
│   │
│   ├── barrage-http/          # HTTP/1.1 + HTTP/2 client
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── client.rs      # unified client interface
│   │       ├── pool.rs        # per-core ConnPool
│   │       ├── dns.rs         # hickory-resolver wrapper
│   │       ├── tls.rs         # monoio-rustls config + resumption cache
│   │       ├── h1/{mod.rs, conn.rs, codec.rs}
│   │       └── h2/{mod.rs, conn.rs, frame.rs, flow.rs, settings.rs, hpack_glue.rs}
│   │
│   ├── barrage-scenario/      # YAML + Lua + ScenarioPlan
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── plan.rs        # ScenarioPlan
│   │       ├── yaml/{mod.rs, schema.rs, validate.rs}
│   │       ├── lua/{mod.rs, vm.rs, stdlib.rs, coroutine.rs}
│   │       └── checks.rs
│   │
│   ├── barrage-metrics/       # HDR, aggregator, outputs
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── histogram.rs   # thread-local + clone-and-reset
│   │       ├── aggregator.rs  # cross-core merge
│   │       ├── output/{terminal.rs, json.rs, prom.rs}
│   │       └── encoding.rs    # HDR base64 + zstd
│   │
│   ├── barrage-cluster/       # leader/agent
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── proto.rs       # MessagePack envelope, msg types
│   │       ├── tls.rs         # mutual TLS, cert pinning
│   │       ├── leader.rs
│   │       └── agent.rs
│   │
│   ├── barrage-cli/           # binary
│   │   └── src/main.rs        # clap, mode dispatch, signal handling
│   │
│   └── barrage-bench/         # criterion benches behind a workspace member
│       └── benches/
│           ├── token_bucket.rs
│           ├── hpack.rs
│           ├── h1_codec.rs
│           ├── histogram.rs
│           └── e2e_localhost.rs
│
└── tests/
    ├── integration/
    │   ├── http1_test.rs       # against hyper test server
    │   ├── http2_test.rs
    │   ├── lua_test.rs
    │   ├── cluster_test.rs     # spawn leader + 2 agents in-process
    │   └── chaos_test.rs       # toxiproxy-style fault injection
    └── fixtures/
        ├── scenarios/*.yaml
        ├── scripts/*.lua
        └── h2_traces/*.bin     # captured h2 frames for parser
```

---

## 17. Dependencies (with versions)

| Crate | Version | Features | Purpose |
|---|---|---|---|
| `monoio` | `^0.2` | `iouring` | async runtime |
| `monoio-rustls` | `^0.3` | — | TLS over Monoio |
| `rustls` | `^0.23` | `ring` | TLS crypto |
| `mlua` | `^0.10` | `lua54`, `async`, `macros` | Lua 5.4 embedding |
| `hdrhistogram` | `^7.5` | `serialization` | HDR histograms (lossless merge) |
| `serde` + `serde_yaml` | `^1` / `^0.9` | — | YAML parsing |
| `rmp-serde` | `^1` | — | MessagePack for cluster proto |
| `httparse` | `^1.9` | — | zero-copy HTTP/1.1 parser |
| `hpack` | `^0.4` | — | HPACK encoder + decoder |
| `hickory-resolver` | `^0.24` | `tokio-runtime` off | async DNS |
| `crossbeam-channel` | `^0.5` | — | cross-thread control + metrics |
| `local-channel` | `^0.1` | — | intra-task channels (no Send) |
| `core_affinity` | `^0.8` | — | CPU pinning |
| `clap` | `^4` | `derive` | CLI |
| `tracing` + `tracing-subscriber` | `^0.1` / `^0.3` | `env-filter`, `json` | logging |
| `rand` + `rand_xoshiro` | `^0.8` / `^0.6` | — | per-core RNG (Xoshiro256++) |
| `humantime` + `humantime-serde` | `^2` / `^1` | — | "30s", "1h30m" |
| `uuid` | `^1` | `v4` | run/agent IDs |
| `zstd` | `^0.13` | — | histogram compression |
| `thiserror` + `anyhow` | `^1` / `^1` | — | errors |

`rand_xoshiro` (Xoshiro256++) replaces the original `SmallRng` — better statistical
quality, equally fast, and supported by `rand`'s ecosystem.

---

## 18. Testing Strategy

### 18.1 Unit
- H1 codec: round-trip encode/decode against canon HTTP/1.1 messages (incl. chunked,
  trailers-as-end-of-stream).
- H2 frame parser: parse captured frames stored under `tests/fixtures/h2_traces/`.
- HPACK: RFC 7541 Appendix C test vectors via `hpack` crate's own tests, plus our
  glue to verify dynamic-table-size adjustments.
- Token bucket: simulated time, verify drain, refill, burst, near-zero precision.
- HDR merge: assert merged histogram == sequential populate.
- Validator: every cross-field rule has a positive + negative case.

### 18.2 Integration
- Spin a `hyper`-based H1 + H2 server in-process; run scenarios; assert counts,
  status codes, latency bounds.
- Cancellation: slow server + low timeout, observe fd count before/after — must
  return to baseline (no leaks).
- Lua: scripts using setup/default/teardown, check, custom metrics.
- Cluster: `leader` + 2 `agent` in-process; verify global RPS, merged histograms.

### 18.3 Chaos
- `toxiproxy` between barrage and the test server: inject latency, bandwidth caps,
  resets, half-closes. Assert error categorisation matches §11 and the run
  completes cleanly.

### 18.4 Benchmark Gates
- `criterion` benchmarks for the hot-path operations (§15) run on every PR.
- A baseline `bench.json` is committed; CI fails if any op regresses by > 10%.
- An end-to-end localhost benchmark targets a `tinyhttp` server; CI asserts
  ≥ 100k req/s/core (as in §2.3) on the GitHub Actions reference runner; failures
  on slower runners log a soft warning instead of failing.

### 18.5 Comparison Baselines
- Same workload run against `wrk`, `wrk2`, `k6`, `hey`, `vegeta`. Outputs (RPS, p50,
  p99) are committed to `tests/baselines/<runner>/<date>.json`. Periodic comparison
  catches large regressions vs. industry tools.

---

## 19. Implementation Phases

### Phase 1 — Core (MVP, ~6 weeks)
Goal: a usable solo-mode barrage, HTTP/1.1 only, YAML config, terminal output.
- M1.1 Monoio worker skeleton + control channel + shutdown
- M1.2 Token bucket + open mode constant + closed mode
- M1.3 HTTP/1.1 client + per-core conn pool + DNS
- M1.4 YAML schema v1 + validator
- M1.5 HDR histograms + per-phase bucketing + atomic snapshots
- M1.6 Terminal + JSON output
- M1.7 §15 benchmark gates wired

Deliverable: solo barrage that beats `wrk` on the reference workload.

### Phase 2 — Production (~6 weeks)
- M2.1 TLS + session resumption
- M2.2 Lua scripting (full stdlib, async http, lifecycle hooks)
- M2.3 Multi-stage profiles + Poisson + ramp/easing + warm-up + drain
- M2.4 HTTP/2 client (frames, HPACK, flow control, GOAWAY)
- M2.5 Prometheus output, structured logging, `doctor` subcommand
- M2.6 Error taxonomy, configurable 4xx/5xx, check failures

### Phase 3 — Scale-Out (~4 weeks)
- M3.1 Cluster proto + TLS + auth
- M3.2 Leader / agent modes
- M3.3 Distributed phase orchestration + time-sync checks
- M3.4 Cross-agent histogram merge + JSON includes per-agent breakdown
- M3.5 Failure handling: agent disconnect/reconnect/leader crash
- M3.6 Dynamic VUser scaling via Little's Law

### Phase 4 — Polish (~3 weeks)
- M4.1 Custom metrics from Lua
- M4.2 `--check` exit codes for CI
- M4.3 Chaos test suite
- M4.4 Comparison-baseline runner
- M4.5 Documentation, examples, migration guide from k6/wrk2

---

## 20. Architecture Decision Records

### ADR-1: io_uring (Monoio) over epoll (Tokio)

**Decision**: thread-per-core Monoio runtime.
**Why**: Submission-queue model lets the kernel batch syscalls; `read`/`write` cost
≈1 syscall amortised vs. epoll's 1 per direction. Owned-buffer I/O eliminates the
poll-readiness round-trip. For load testing, where every cycle on the dispatcher
matters, this is decisive (≈1.3–1.6× throughput observed on prior internal experiments).
**Cost**: Linux 5.10+ only; non-Send futures complicate library reuse (many crates
assume Send).
**Mitigation**: project structure isolates non-Send code to `barrage-core` and
`barrage-http`; cross-thread plumbing uses `crossbeam-channel`.

### ADR-2: Custom HTTP/2 client (no `h2` crate)

**Decision**: write H2 frames + flow control + stream FSM in-house; reuse `hpack`
crate for HPACK encode + decode.
**Why**: `h2` is built on `tokio::io::{AsyncRead, AsyncWrite}`; bridging to Monoio's
owned-buffer model requires `monoio-compat`, which adds a memcpy per read/write.
Microbench: ≈8% throughput loss at 60k req/s/core on a 1 KiB workload — exceeds the
budget. Writing H2 framing is a few thousand lines, well-bounded.
**Why not also a custom HPACK?** (Rev. 1 said yes; rev. 2 says no.) The `hpack` crate
is small, RFC 7541 compliant, and allocates only on dynamic-table resize. The
in-house decoder was a yak-shave; rejected.
**Cost**: H2 compliance bugs are our responsibility. Mitigation: extensive frame
fixtures, fuzz tests (cargo-fuzz on the frame parser).

### ADR-3: Lua over JavaScript

**Decision**: embed `mlua` (Lua 5.4), no JS.
**Why**: smaller VM (~600 KiB), trivial coroutine model maps to async per-VUser, no
GC pause concerns at our scale, mature `mlua` async support over Monoio. JS via
QuickJS or rquickjs would also work but k6's JS surface area is what we are
**not** competing with — barrage is for users who want low overhead, not breadth.
**Cost**: smaller user base familiar with Lua. Mitigation: YAML covers 80% of cases
and is JS/Python-friendly to write.

### ADR-4: Per-core connection pool (not per-VUser, not global)

**Decision**: one pool per WorkerCore, keyed by Authority.
**Why per-core vs. global**: cross-thread sharing requires `Arc<Mutex<...>>` on the
hot path — locking, atomic refcounts, false sharing. Single-thread `Rc<RefCell<...>>`
is allocation-free and lock-free.
**Why not per-VUser**: 1000 VUsers × 6 conns = 6000 sockets per core; servers
cap per-IP; reuse across iterations is wasted.
**Cost**: VUsers may step on each other's connection state. Mitigation: opt-in
`connection_affinity` for stateful workloads.

### ADR-5: HDR histograms + record_correct over manual bucketing

**Decision**: `hdrhistogram` crate, 1 µs–60 s, 3 sig. fig., `record_correct` for CO.
**Why**: lossless merge across cores and agents, well-known semantics, works with
`hdr-plot` and other tooling. CO compensation is a single API call, vs. having to
implement Tene's interval method ourselves.
**Cost**: ~50 KiB per histogram. Mitigation: cap per-core histograms at 64
(phase × scenario combinations); validator enforces.

### ADR-6: Cluster control plane in MessagePack over TLS

**Decision**: not HTTP; not gRPC.
**Why**: HTTP overhead irrelevant on the control plane (low traffic) but adds
runtime complexity if reused from the load path; gRPC pulls in `prost` + `tonic`
+ Tokio (we don't want Tokio anywhere in the binary). Length-prefixed MessagePack
is ~50 lines of code, MessagePack is binary-stable, and we already use it.
**Cost**: bespoke wire protocol — needs versioning discipline. Addressed by the
`version: u8` envelope field and the schema in §12.2.

### ADR-7: Per-VUser warm-up excluded from final stats

**Decision**: a `warmup` phase precedes load; its data is captured but excluded
from the final-summary aggregate (still in JSON under `phases[0]`).
**Why**: cold connections (TCP handshake, TLS handshake, HPACK table empty,
DNS not cached) skew the first thousands of measurements upward. Industry
practice: discard warm-up.
**Cost**: confusion if users compare wall-clock duration to stats duration.
Mitigation: terminal output prints `Duration: 90 s (warmup 5 s + load 85 s)`.

---

## 21. Open Questions

Most rev. 1 questions are now resolved (see ADRs and §6.3). Remaining:

| # | Question | Notes | Decision needed by |
|---|---|---|---|
| 1 | Should `barrage doctor` also probe target reachability? | Adds a startup HTTP HEAD; cleanly fail-fast. | Phase 2 |
| 2 | Histogram persistence between resumed runs? | Requires sidecar file format; may bloat scope. | Phase 4 |
| 3 | Lua sandbox stricter than mlua's defaults (no `os.execute`, `io.open`)? | Default-deny, opt-in via flag. Recommended yes. | Phase 2 |
| 4 | `barrage init` template generator? | Nice DX but optional. | Phase 4 |
| 5 | Support for `Authorization` rotation hooks at the YAML level? | Currently Lua-only; YAML extension possible. | Phase 4 |

---

## 22. Glossary

| Term | Meaning |
|---|---|
| **Authority** | `(scheme, host, port)` |
| **Closed model** | Fixed VUsers loop; RPS emerges |
| **CO / Coordinated Omission** | Tail-latency measurement bias under saturation |
| **HDR histogram** | High Dynamic Range histogram, lossless merge |
| **HPACK** | HTTP/2 header compression (RFC 7541) |
| **Open model** | Rate-driven dispatch; latency emerges |
| **Service time** | Wall-clock from request sent to response received |
| **Intended latency** | Wall-clock from scheduled dispatch to response received |
| **Phase / Stage** | Contiguous segment of the load profile |
| **VUser** | Virtual user, one Monoio-local task |
| **WorkerCore** | One pinned OS thread = one Monoio runtime |

---

*End of design document. Subject to revision as implementation proceeds. Treat ADRs
as authoritative; if you change one, raise the document version.*
