# MeerStack patches on Saluki

This fork (`meerstack-inc/saluki`) carries a small set of patches on top of a pinned upstream
release. The policy:

- **Pinned base.** Each base has its own branch, `meer/<upstream tag>`. The current base is
  `meer/1.9.3` (upstream tag `1.9.3`, commit `92f58552341e6d0a5a369f00733969983142915d`). ADP 1.9 is
  paired with Datadog Agent 7.87 (`.datadog-agent-release-lines.jsonl`).
- **Fewer than 10 patches.** Each patch is one commit, on its own topic branch, with a test and a
  release note in Saluki's style, merged into the base branch through a pull request.
- **Upstream first.** If a change is useful to upstream, we propose it to `DataDog/saluki` and drop
  the fork patch when upstream ships it. A change goes into our own crates or launcher, not into
  this fork, if configuration can do it.
- **Rebase on upgrade.** When we move to a new upstream release, we create `meer/<new tag>` from
  that tag and replay the patches that upstream has not taken. This file is updated in that step.

## Patches

| # | Topic branch | Pull request | Upstream status |
|---|--------------|--------------|-----------------|
| 1 | `meer/series-interval` | https://github.com/meerstack-inc/saluki/pull/1 | Candidate for upstream |
| 2 | `meer/events-intake` | https://github.com/meerstack-inc/saluki/pull/2 | Fork only |
| 3 | `meer/agent-headers` | https://github.com/meerstack-inc/saluki/pull/3 | Fork only (the payload header part is a candidate) |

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
Agent's field order and sorted, de-duplicated tags. ADP 1.9.3 sends them to
`/api/v1/events_batch`. Our intake and the parity harness expect the Agent's shape.

Change: the events encoder buffers up to 100 events per flush and writes one `/intake/`
payload. If the payload is too large, it splits the batch in halves. The forwarder maps `/intake/`
to the endpoint name `intake`. ADP gives the encoder the host name for `internalHostname`. The
DogStatsD source no longer sets `source_type_name = "api"` on events without an `s:` field: the
Agent puts them in the `api` group but does not write the field.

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

## Compatibility differences that need no patch

### Timing unit

ADP 1.9.3 already has `dogstatsd_set_timing_unit` (default `false`), the same as Agent 7.87.
Agent 7.86 always set the unit. To compare with 7.86, set
`DD_DOGSTATSD_SET_TIMING_UNIT=true`. Against 7.87 the default is correct: the 7.87.0-rc.3
parity baseline sends an empty unit for timings.

### API listen addresses

ADP takes its defaults (`0.0.0.0:5100` and `0.0.0.0:5101`) from the Agent configuration schema
that Saluki vendors, so a patch here would change shared schema data. Our launcher sets
`DD_DATA_PLANE_API_LISTEN_ADDRESS=tcp://127.0.0.1:5100` and
`DD_DATA_PLANE_SECURE_API_LISTEN_ADDRESS=tcp://127.0.0.1:5101` instead.
