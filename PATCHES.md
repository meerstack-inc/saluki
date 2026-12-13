# MeerStack patches on Saluki

This fork (`meerstack-inc/saluki`) carries a small set of patches on top of a pinned upstream
release. The policy:

- **Pinned base.** Each base has its own branch, `meer/<upstream version>`. The current base is
  `meer/1.10.0`: upstream `main` at `b6932b1f5f655eb56b5fe2b6138dbe1986665add` (Cargo version
  1.10.0; upstream has no tag for it). ADP 1.10 is paired with Datadog Agent 7.88
  (`.datadog-agent-release-lines.jsonl`). Agent 7.88 has no release yet, so the parity baseline is
  still 7.87.0-rc.3.
- **At most 20 patches** (ADR-048 in MeerAgent). Each patch is on its own topic branch, with a
  test and a release note in Saluki's style, and is merged into the base branch through a pull
  request. A patch is one commit, except where a pure rename is split out so that git follows the
  move on rebase (patch 5). Build-only patches, which change no runtime behaviour (patch 4, the
  build profile), need no test or release note.
- **Upstream first.** If a change is useful to upstream, we propose it to `DataDog/saluki` and drop
  the fork patch when upstream ships it. A change goes into our own crates or launcher, not into
  this fork, if configuration can do it.
- **Rebase on upgrade.** When we move to a new upstream release, we create `meer/<new tag>` from
  that tag and replay the patches that upstream has not taken. This file is updated in that step.

## Patches

| # | Topic branch | Pull request | Commit on `meer/1.10.0` | Upstream status |
|---|--------------|--------------|-------------------------|-----------------|
| 1 | `meer-1.10/series-interval` | https://github.com/meerstack-inc/saluki/pull/14 | `bcc56be45d4` | Candidate for upstream |
| 2 | `meer-1.10/events-intake` | https://github.com/meerstack-inc/saluki/pull/15 | `a8f30f8224d` | Fork only |
| 3 | `meer-1.10/agent-headers` | https://github.com/meerstack-inc/saluki/pull/16 | `e7bb70c3da3` | Fork only (the payload header part is a candidate) |
| 4 | `meer-1.10/meer-release-profile` | https://github.com/meerstack-inc/saluki/pull/17 | `493af732409` | Fork only |
| 5 | `meer-1.10/embed` | https://github.com/meerstack-inc/saluki/pull/18 | `6fa9728573a`, `d62541289f2` | Fork only |
| 6 | `meer-1.10/series-origin` | https://github.com/meerstack-inc/saluki/pull/20 | `ab761ef1269` | Candidate for upstream |
| 7 | `meer-1.10/udp-recv-thread` | https://github.com/meerstack-inc/saluki/pull/13 | `1956f8a4c55` | Candidate for upstream |
| 8 | `meer-1.10/forwarder-purge` | https://github.com/meerstack-inc/saluki/pull/19 | `fa8a87a842b` | Candidate for upstream |
| 9 | `meer-1.10/dsd-only` | https://github.com/meerstack-inc/saluki/pull/10 | `e84da356078` | Fork only |
| 10 | `meer-1.10/udp-order` | https://github.com/meerstack-inc/saluki/pull/11 | `0e73eb74369` | Candidate for upstream |

The patches were merged into `meer/1.10.0` in the order 1, 2, 3, 4, 5, 8, 7, 6, 9 and 10. The
table gives the commit each one became. Builds pin a commit on `meer/1.10.0`. The earlier
`meer-1.10/m1` branch, which stacked patches 1-6 and 8 for MeerAgent's M1 launcher, is retired.

### 1. DogStatsD series carry the 10 s bucket interval

Why: the Agent's time sampler writes `interval = 10` (its `bucketSize`) on every DogStatsD series it
flushes: counts, gauges and sets, not only rates. ADP writes an interval only on rates, so the
intake sees `interval = 0` for the other types. In the first parity run (ADP 1.9.3 against
DogStatsD 7.86.0) this was 22 of the 42 differences.

Change: `encoders/datadog/metrics` takes the interval from the metric value for rates and uses
10 s for counts, gauges and sets that came from DogStatsD. Metrics from other origins do not
change. The V1, V2 and V3 series encoders all use the same rule.

Upstream status: a plain correctness fix. Candidate for an upstream pull request.

### 2. Events go to `/intake/` in the Agent's payload shape

Why: the Agent sends DogStatsD events as JSON to `/intake/`:
`{"apiKey":"","events":{"<source type or api>":[...]},"internalHostname":"<host>"}`, with the
Agent's field order and sorted, de-duplicated tags. Upstream ADP sends them to
`/api/v1/events_batch` (as protobuf since 1.10). Our intake and the parity harness expect the Agent's shape.

Change: the events encoder buffers up to 100 events per flush and writes one `/intake/`
payload. If the payload is too large, it splits the batch in halves. The forwarder maps `/intake/`
to the endpoint name `intake`. ADP gives the encoder the host name for `internalHostname`. The
DogStatsD source no longer sets `source_type_name = "api"` on events without an `s:` field: the
Agent puts them in the `api` group but does not write the field. Events may carry the Agent's
`event_type` (written last, only when set), which the Agent Startup and Agent Shutdown events use;
the encoder does not fill the arrival time into an event that has one, so the shutdown event keeps
`"timestamp":0` as in the Agent.

The `event_type` field (a 24-byte `MetaString`) grows `EventD` from 208 to 232 bytes, so the budget in
saluki-core's `core_event_types_stay_within_size_budget` is 232. `Event` stays at 344 bytes: its
largest variant is `Trace`.

Upstream status: fork only. Upstream moved events to `events_batch` on purpose. The test
intakes under `test/correctness` and `antithesis` still accept only `events_batch` and are not
changed here.

### 3. Agent identity headers

Why: the Agent forwarder sends `DD-Agent-Version: <agent version>` and
`User-Agent: datadog-agent/<agent version>` on every request, and `DD-Agent-Payload: <agent-payload
version>` on protobuf payloads. ADP sends its own name and version. Back ends and our intake
use these headers to choose the decoder and to tell agents apart.

Change: the version headers report the paired Agent version. This is the build-time
`DD_AGENT_VERSION` when set, else `7.87.0-rc.3` (the Agent build our 7.87 parity baseline records). Series V2, sketches and series V3 requests carry
`DD-Agent-Payload: v5.0.217` (the agent-payload version in Agent 7.87's `go.mod`). JSON payloads
do not carry it, the same as the Agent.

Upstream status: fork only for the version headers. Upstream identifies ADP on purpose. The
`DD-Agent-Payload` part is a candidate for upstream. A runtime setting for the reported version
(through the schema overlay) is a follow-up.

### 4. The `meer-release` build profile

Why: MeerStack ships ADP in small images and on small hosts. On 1.10.0 aarch64 the
`optimized-release` binary is 24.0 MB; with `opt-level = "s"` and `strip = true` it is 16.0 MB.
In the lading key-point runs, CPU and RSS of the `opt-level = "s"` build were within noise of
`optimized-release`. `opt-level = "z"` with `panic = "abort"` cost 30-40% more CPU and was
rejected.

Change: a `meer-release` profile that inherits `optimized-release` and sets `opt-level = "s"`
and `strip = true`, and a `build-adp-meer` Makefile target. Our builds use this profile.

Upstream status: fork only. Upstream's profiles are unchanged.

### 5. Embeddable data plane

The MeerStack dogstatsd binary runs ADP in its own process. `agent-data-plane` is also a library:
`agent_data_plane::run(args)` is the entry point, and the binary's `main.rs` only sets the
allocator. `extension::register_topology_extension` lets the embedding binary add its own
components (MeerAgent's DogStatsD self-telemetry) to the topology after ADP's own, with the
resolved config and hostname. With no extension registered, behaviour is unchanged.

The patch is two commits: a pure rename of `main.rs` to `lib.rs`, then the library changes and
the new `main.rs`. With the rename on its own, a rebase carries upstream changes to `main.rs` into
`lib.rs`. It was merged without squashing, so both commits are on `meer/1.10.0`.

Upstream status: fork only.

### 6. Agent origin on every series

The Agent writes origin metadata on every series and sketch. Metrics without other origin
metadata, including those with a source type name, get product 10 (the Agent) with no category
or service; ADP now does the same in the V2 series encoder, the V2 sketch encoder and the V3
encoder (`MetricOrigin::agent_origin_metadata`).
`MetricOrigin::agent_time_sampler()` marks metrics the Agent samples itself
(`datadog.dogstatsd.started`). Like DogStatsD series, its counts, gauges and sets get the 10 s
interval.

Upstream status: candidate for upstream.

### 7. DogStatsD UDP datagrams are received on a dedicated thread

Why: the UDP receive task shared the main runtime with the decoders, the
aggregator and the encoders. At 2 vCPUs a long poll elsewhere, such as an aggregator flush, kept
it from running for 20-85 ms, and the kernel receive buffer overflowed: at 500k values/s over
UDP, about 1,650 datagrams were dropped in 30 s, while the workers had idle time.

Change: each UDP stream runs on a current-thread runtime on its own thread, named `dsd-recv-udp`,
with its socket registered there through a duplicated file descriptor. The handler stays a child of
the listener's supervisor. Keeping one sender's datagrams in order across 1.10's decoder pool is
patch 10.

Unix datagram sockets stay on the shared runtime (pull request 23, branch
`meer-1.10/recv-thread-udp-only`; pull request 13 gave them a thread too). At a steady 100k values/s
they lost nothing without the thread, and it cost 25-30 MiB of RSS. Pull request 23 holds the burst
check that must pass before it merges.

The thread is the purpose of this patch, so `sources/dogstatsd/receive_runtime.rs` is on the allowlist
of the architecture test `only_allowlisted_lib_files_spawn_os_threads`.

Upstream status: candidate for upstream.

### 8. The forwarder sends what is still queued when it stops

Why: at stop, the Agent's forwarder keeps sending the transactions never tried yet, for up to
`forwarder_stop_timeout` (2 s by default). ADP stopped dispatching as soon as an endpoint's
transaction channel closed, so the payloads of the final flush were dropped unless disk persistence
was enabled. DogStatsD's final `datadog.dogstatsd.running` series never reached the intake.

Change: `ForwarderConfiguration::stop_timeout` comes from `forwarder_stop_timeout`. Once the channel
closes, an endpoint loop keeps dispatching its high-priority queue and waits for the requests in
flight, until both are empty or the timeout passes; then it settles in-flight requests and flushes
as before. Retry-queue transactions are not sent then. A zero timeout keeps the old behaviour.

Upstream status: candidate for upstream.

### 9. Optional OTLP, APM and checks IPC pipelines

Why: MeerAgent's DogStatsD-only build does not need ADP's OTLP receiver, APM pipeline or checks
IPC pipeline.

Change: `agent-data-plane` has the Cargo features `otlp`, `apm` and `checks-ipc`, all on by
default, so the default build is unchanged. A build without one of them treats that pipeline as
disabled: if the configuration turns it on, ADP logs an error and runs without it.

Upstream status: fork only.

### 10. One sender's datagrams are decoded in order

Why: 1.10 decodes DogStatsD datagrams on a pool of workers and balances each datagram on its own,
so a burst from one sender can be decoded by several workers in parallel. Two gauges for the same
context in one bucket could then reach the aggregator in the wrong order, and the earlier value
won (a parity flake, `parity.gauge.last`).

Change: `WorkQueueSender::send_keyed` sends items with the same key to the same worker, in order,
and waits on that worker when its queue is full. Connectionless DogStatsD reads are keyed by
sender: the socket address for UDP, the PID for Unix datagrams with credentials, and the
listener otherwise. Different senders still spread over the decoders.

Upstream status: candidate for upstream.

## CI

`.github/workflows/meer-ci.yml` and `ci/meer/` are ours: upstream's compile and test CI runs in
Datadog's GitLab. Carry them over when a new base branch is created. The repository is public, so
this CI runs only on GitHub-hosted runners, with a read-only token and no secrets.

## Base history

- `meer/1.9.3` (upstream tag `1.9.3`, `92f58552341e6d0a5a369f00733969983142915d`): the first base.
  Its `meer/<topic>` branches and pull requests are kept as an archive.
- `meer/1.10.0` (2026-12-13): the current base. The patches were replayed as `meer-1.10/<topic>`
  branches after parity (0 differences against 7.87.0-rc.3) and the DogStatsD benchmark passed.
  Patch 2 conflicted the most: upstream rewrote the events encoder to send protobuf to
  `/api/v1/events_batch`, and the fork's JSON `/intake/` encoder replaces it as a whole.
  Patches 1, 3, 4 and 5 had small conflicts (imports, one struct field, the Makefile, `main.rs`)
  and test updates for 1.10's APIs. The rest applied cleanly.

## Compatibility differences that need no patch

### Timing unit

ADP (since 1.9.3) has `dogstatsd_set_timing_unit` (default `false`), the same as Agent 7.87.
Agent 7.86 always set the unit. To compare with 7.86, set
`DD_DOGSTATSD_SET_TIMING_UNIT=true`. Against 7.87 the default is correct: the 7.87.0-rc.3
parity baseline sends an empty unit for timings.

### API listen addresses

ADP takes its defaults (`0.0.0.0:5100` and `0.0.0.0:5101`) from the Agent configuration schema
that Saluki vendors, so a patch here would change shared schema data. Our launcher sets
`DD_DATA_PLANE_API_LISTEN_ADDRESS=tcp://127.0.0.1:5100` and
`DD_DATA_PLANE_SECURE_API_LISTEN_ADDRESS=tcp://127.0.0.1:5101` instead.
