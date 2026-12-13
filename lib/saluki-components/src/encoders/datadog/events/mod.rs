use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use http::{uri::PathAndQuery, HeaderValue, Method, Uri};
use saluki_common::iter::ReusableDeduplicator;
use saluki_core::{
    accounting::{MemoryBounds, MemoryBoundsBuilder},
    components::{encoders::*, BuildContext},
    data_model::{
        event::{eventd::EventD, Event, EventType},
        payload::{HttpPayload, Payload, PayloadMetadata, PayloadType},
        tags::Tag,
    },
    observability::ComponentMetricsExt as _,
    topology::PayloadsDispatcher,
};
use saluki_error::GenericError;
use saluki_io::compression::CompressionScheme;
use saluki_metrics::MetricsBuilder;
use stringtheory::MetaString;
use tracing::{debug, error, warn};

use crate::common::datadog::{
    clamp_payload_limits,
    io::RB_BUFFER_CHUNK_SIZE,
    request_builder::{EndpointEncoder, RequestBuilder, RequestBuilderError},
    telemetry::ComponentTelemetry,
    DEFAULT_INTAKE_COMPRESSED_SIZE_LIMIT, DEFAULT_INTAKE_UNCOMPRESSED_SIZE_LIMIT,
};

const MAX_EVENTS_PER_PAYLOAD: usize = 100;

/// Group name that the Datadog Agent uses for events without a source type name.
const DEFAULT_EVENT_GROUP: &str = "api";

static CONTENT_TYPE_JSON: HeaderValue = HeaderValue::from_static("application/json");

/// Datadog Events incremental encoder.
///
/// Generates Datadog Events payloads for the Datadog platform. The payloads have the same shape as the payloads that the
/// Datadog Agent sends to the `/intake/` endpoint: a JSON object that groups the events by their source type name.
#[derive(Debug)]
pub struct DatadogEventsConfiguration {
    /// Maximum compressed size, in bytes, of an events payload.
    ///
    /// This uses the same generic event payload setting as the Datadog Agent. The effective value is clamped to the
    /// global intake limit of 3,200,000 bytes. If set to `0`, every non-empty compressed payload exceeds the limit and is
    /// dropped during flush.
    ///
    /// Defaults to 2,621,440 bytes.
    pub max_payload_size: usize,

    /// Maximum uncompressed size, in bytes, of an events payload.
    ///
    /// This uses the same generic event payload setting as the Datadog Agent. The effective value is clamped to the
    /// global intake limit of 62,914,560 bytes. Values smaller than the minimum endpoint framing size prevent the
    /// request builder from starting.
    ///
    /// Defaults to 4,194,304 bytes.
    pub max_uncompressed_payload_size: usize,

    /// Compression kind to use for the request payloads.
    ///
    /// Defaults to `zstd`.
    pub compressor_kind: String,

    /// The compression level to use when `zstd` is the algorithm.
    ///
    /// Ignored for algorithms other than `zstd`.
    pub zstd_level: i32,

    /// Whether to log event payload contents before encoding.
    ///
    /// This logs decoded event objects, not the encoded HTTP body.
    ///
    /// Defaults to `false`.
    pub log_payloads: bool,

    /// Hostname for the `internalHostname` field of each payload.
    ///
    /// The Datadog Agent writes its own hostname to this field.
    pub internal_hostname: MetaString,
}

#[async_trait]
impl IncrementalEncoderBuilder for DatadogEventsConfiguration {
    type Output = DatadogEvents;

    fn input_event_type(&self) -> EventType {
        EventType::EventD
    }

    fn output_payload_type(&self) -> PayloadType {
        PayloadType::Http
    }

    async fn build(&self, context: BuildContext) -> Result<Self::Output, GenericError> {
        let metrics_builder = MetricsBuilder::from_component_context(context.component_context());
        let telemetry = ComponentTelemetry::from_builder(&metrics_builder);
        let compression_scheme = CompressionScheme::new(&self.compressor_kind, self.zstd_level);

        // Create our request builder.
        //
        // Each input of the request builder is a whole batch of events, because the events of a payload are grouped by
        // their source type name. One batch makes one payload.
        let encoder = EventsEndpointEncoder::new(self.internal_hostname.clone());
        let mut request_builder = RequestBuilder::new(encoder, compression_scheme, RB_BUFFER_CHUNK_SIZE).await?;
        let (uncompressed_limit, compressed_limit) = clamp_payload_limits(
            self.max_uncompressed_payload_size,
            self.max_payload_size,
            DEFAULT_INTAKE_UNCOMPRESSED_SIZE_LIMIT,
            DEFAULT_INTAKE_COMPRESSED_SIZE_LIMIT,
        );
        request_builder.with_len_limits(uncompressed_limit, compressed_limit)?;
        request_builder.with_max_inputs_per_payload(1);

        Ok(DatadogEvents {
            request_builder,
            pending_events: Vec::with_capacity(MAX_EVENTS_PER_PAYLOAD),
            telemetry,
            log_payloads: self.log_payloads,
        })
    }
}

impl MemoryBounds for DatadogEventsConfiguration {
    fn specify_bounds(&self, builder: &mut MemoryBoundsBuilder) {
        // TODO: How do we properly represent the requests we can generate that may be sitting around in-flight?
        //
        // Theoretically, we'll end up being limited by the size of the downstream forwarder's interconnect, and however
        // many payloads it will buffer internally... so realistically the firm limit boils down to the forwarder itself
        // but we'll have a hard time in the forwarder knowing the maximum size of any given payload being sent in, which
        // then makes it hard to calculate a proper firm bound even though we know the rest of the values required to
        // calculate the firm bound.
        builder.minimum().with_single_value::<DatadogEvents>("component struct");

        builder
            .firm()
            // Capture the size of the pending events buffer, which holds the events of the next payload until it is
            // flushed, and which the request builder keeps in case it needs to re-encode them.
            .with_array::<EventD>("events pending buffer", MAX_EVENTS_PER_PAYLOAD);
    }
}

pub struct DatadogEvents {
    request_builder: RequestBuilder<EventsEndpointEncoder>,
    pending_events: Vec<EventD>,
    telemetry: ComponentTelemetry,
    log_payloads: bool,
}

#[async_trait]
impl IncrementalEncoder for DatadogEvents {
    async fn process_event(&mut self, event: Event) -> Result<ProcessResult, GenericError> {
        let mut eventd = match event.try_into_event_d() {
            Some(eventd) => eventd,
            None => return Ok(ProcessResult::Continue),
        };

        if self.pending_events.len() >= MAX_EVENTS_PER_PAYLOAD {
            return Ok(ProcessResult::FlushRequired(Event::EventD(eventd)));
        }

        // Like the Datadog Agent's aggregator, give an event without a timestamp the time at which it arrives. The
        // Agent's own events, which carry an event type, keep their timestamp even when they have none: the Agent sends
        // its `Agent Shutdown` event straight to the intake, past the aggregator, with a zero timestamp.
        if eventd.timestamp().is_none() && eventd.event_type().is_none() {
            eventd.set_timestamp(unix_now_secs());
        }

        if self.log_payloads {
            debug!(event = ?eventd, "Flushing event.");
        }

        self.pending_events.push(eventd);
        Ok(ProcessResult::Continue)
    }

    async fn flush(&mut self, dispatcher: &PayloadsDispatcher) -> Result<usize, FlushError> {
        let mut dispatched_events = 0;
        let pending_events = self.pending_events.len();
        if pending_events == 0 {
            return Ok(0);
        }

        let mut batch = std::mem::replace(&mut self.pending_events, Vec::with_capacity(MAX_EVENTS_PER_PAYLOAD));

        // The Datadog Agent sorts the events of a payload by their source type name, so that each group is written once.
        batch.sort_by(|a, b| a.source_type_name().cmp(&b.source_type_name()));

        // A batch that doesn't fit into one payload is split in two, until each part fits or holds a single event.
        let mut batches = vec![batch];
        //
        // The request builder takes ownership of its input, and drops it when the input exceeds the uncompressed size
        // limit. A batch of several events is therefore encoded from a copy, so that it can still be split. Events are
        // rare compared to metrics, so the copy costs little.
        while let Some(mut batch) = batches.pop() {
            let input = if batch.len() > 1 {
                EventsBatch(batch.clone())
            } else {
                EventsBatch(std::mem::take(&mut batch))
            };

            match self.request_builder.encode(input).await {
                Ok(None) => {}
                Ok(Some(_)) | Err(RequestBuilderError::InputExceedsUncompressedLimit { .. }) if batch.len() > 1 => {
                    let second_half = batch.split_off(batch.len() / 2);
                    batches.push(second_half);
                    batches.push(batch);
                    continue;
                }
                Ok(Some(_)) | Err(RequestBuilderError::InputExceedsUncompressedLimit { .. }) => {
                    warn!("Event is too large to fit into a payload. Dropping it.");
                    continue;
                }
                Err(e) => {
                    if e.is_recoverable() {
                        warn!(error = %e, "Failed to encode Datadog events due to recoverable error. Continuing...");
                        continue;
                    }

                    return Err(FlushError::new(
                        dispatched_events,
                        GenericError::from(e).context("Failed to encode Datadog events due to unrecoverable error."),
                    ));
                }
            }

            let maybe_requests = self.request_builder.flush().await;
            for maybe_request in maybe_requests {
                match maybe_request {
                    Ok((_inputs, events, _uncompressed_len, request)) => {
                        let payload_meta = PayloadMetadata::from_event_count(events);
                        let http_payload = HttpPayload::new(payload_meta, request);
                        let payload = Payload::Http(http_payload);

                        dispatcher
                            .dispatch(payload)
                            .await
                            .map_err(|source| FlushError::new(dispatched_events, source))?;
                        dispatched_events += events;
                    }
                    Err(e) => error!(error = %e, "Failed to build Datadog events payload. Continuing..."),
                }
            }
        }

        // Events that were queued but not dispatched were in a payload that couldn't be built, such as one that exceeded
        // the size limit and couldn't be split. They're gone, so report them as dropped.
        let dropped_events = pending_events.saturating_sub(dispatched_events);
        if dropped_events > 0 {
            self.telemetry.events_dropped_encoder().increment(dropped_events as u64);
        }

        Ok(dispatched_events)
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// The events of one payload, sorted by their source type name.
#[derive(Debug)]
struct EventsBatch(Vec<EventD>);

#[derive(Debug)]
struct EventsEndpointEncoder {
    internal_hostname: MetaString,
    tags_deduplicator: ReusableDeduplicator<Tag>,
}

impl EventsEndpointEncoder {
    fn new(internal_hostname: MetaString) -> Self {
        Self {
            internal_hostname,
            tags_deduplicator: ReusableDeduplicator::new(),
        }
    }
}

impl EndpointEncoder for EventsEndpointEncoder {
    type Input = EventsBatch;
    type EncodeError = serde_json::Error;

    fn encoder_name() -> &'static str {
        "events"
    }

    fn compressed_size_limit(&self) -> usize {
        DEFAULT_INTAKE_COMPRESSED_SIZE_LIMIT
    }

    fn uncompressed_size_limit(&self) -> usize {
        DEFAULT_INTAKE_UNCOMPRESSED_SIZE_LIMIT
    }

    fn input_data_point_count(&self, input: &Self::Input) -> usize {
        // Count events as data points, so that a flushed request reports how many events it holds.
        input.0.len()
    }

    fn encode(&mut self, input: &Self::Input, buffer: &mut Vec<u8>) -> Result<(), Self::EncodeError> {
        write_events_payload(&input.0, &self.internal_hostname, buffer, &mut self.tags_deduplicator)
    }

    fn endpoint_uri(&self) -> Uri {
        PathAndQuery::from_static("/intake/").into()
    }

    fn endpoint_method(&self) -> Method {
        Method::POST
    }

    fn content_type(&self) -> HeaderValue {
        CONTENT_TYPE_JSON.clone()
    }
}

/// Writes a payload in the shape of the Datadog Agent's `/intake/` events payload.
///
/// The shape is `{"apiKey":"","events":{"<source type name>":[<event>,...],...},"internalHostname":"<hostname>"}`.
/// `events` must be sorted by their source type name. An event without a source type name goes in the `api` group.
fn write_events_payload(
    events: &[EventD], internal_hostname: &str, buf: &mut Vec<u8>, tags_deduplicator: &mut ReusableDeduplicator<Tag>,
) -> Result<(), serde_json::Error> {
    buf.extend_from_slice(br#"{"apiKey":"","events":{"#);

    let mut current_group = None;
    for eventd in events {
        let group = eventd.source_type_name().unwrap_or(DEFAULT_EVENT_GROUP);
        if current_group == Some(group) {
            buf.push(b',');
        } else {
            if current_group.is_some() {
                buf.extend_from_slice(b"],");
            }
            write_json_string(buf, group)?;
            buf.extend_from_slice(b":[");
            current_group = Some(group);
        }

        write_event(eventd, buf, tags_deduplicator)?;
    }
    if current_group.is_some() {
        buf.push(b']');
    }

    buf.extend_from_slice(br#"},"internalHostname":"#);
    write_json_string(buf, internal_hostname)?;
    buf.push(b'}');

    Ok(())
}

/// Writes one event with the fields, and in the field order, of the Datadog Agent.
fn write_event(
    eventd: &EventD, buf: &mut Vec<u8>, tags_deduplicator: &mut ReusableDeduplicator<Tag>,
) -> Result<(), serde_json::Error> {
    buf.extend_from_slice(br#"{"msg_title":"#);
    write_json_string(buf, eventd.title())?;
    buf.extend_from_slice(br#","msg_text":"#);
    write_json_string(buf, eventd.text())?;
    buf.extend_from_slice(br#","timestamp":"#);
    buf.extend_from_slice(eventd.timestamp().unwrap_or_default().to_string().as_bytes());

    if let Some(priority) = eventd.priority() {
        buf.extend_from_slice(br#","priority":"#);
        write_json_string(buf, priority.as_str())?;
    }

    buf.extend_from_slice(br#","host":"#);
    write_json_string(buf, eventd.hostname().unwrap_or_default())?;

    // Like the Datadog Agent's aggregator, write the tags sorted and without duplicates.
    let chained_tags = eventd.tags().into_iter().chain(eventd.origin_tags());
    let mut tags = tags_deduplicator
        .deduplicated(chained_tags)
        .map(|tag| tag.as_str())
        .collect::<Vec<_>>();
    if !tags.is_empty() {
        tags.sort_unstable();
        buf.extend_from_slice(br#","tags":["#);
        for (i, tag) in tags.iter().enumerate() {
            if i > 0 {
                buf.push(b',');
            }
            write_json_string(buf, tag)?;
        }
        buf.push(b']');
    }

    if let Some(alert_type) = eventd.alert_type() {
        buf.extend_from_slice(br#","alert_type":"#);
        write_json_string(buf, alert_type.as_str())?;
    }

    if let Some(aggregation_key) = eventd.aggregation_key() {
        buf.extend_from_slice(br#","aggregation_key":"#);
        write_json_string(buf, aggregation_key)?;
    }

    if let Some(source_type_name) = eventd.source_type_name() {
        buf.extend_from_slice(br#","source_type_name":"#);
        write_json_string(buf, source_type_name)?;
    }

    if let Some(event_type) = eventd.event_type() {
        buf.extend_from_slice(br#","event_type":"#);
        write_json_string(buf, event_type)?;
    }

    buf.push(b'}');

    Ok(())
}

fn write_json_string(buf: &mut Vec<u8>, value: &str) -> Result<(), serde_json::Error> {
    serde_json::to_writer(buf, value)
}

#[cfg(test)]
mod tests {
    use saluki_common::iter::ReusableDeduplicator;
    use saluki_core::{
        components::{encoders::*, BuildContext},
        data_model::{
            event::{
                eventd::{AlertType, EventD, Priority},
                Event,
            },
            tags::{Tag, TagSet},
        },
        topology::{OutputName, PayloadsDispatcher},
    };
    use stringtheory::MetaString;
    use tokio::sync::mpsc;

    use super::{write_events_payload, DatadogEventsConfiguration, MAX_EVENTS_PER_PAYLOAD};

    fn tag_set<const N: usize>(tags: [&'static str; N]) -> TagSet {
        tags.into_iter().map(Tag::from_static).collect()
    }

    fn payload_of(events: &[EventD]) -> String {
        let mut buf = Vec::new();
        let mut tags_deduplicator = ReusableDeduplicator::new();
        write_events_payload(events, "agent-host", &mut buf, &mut tags_deduplicator).expect("payload should encode");
        String::from_utf8(buf).expect("payload should be UTF-8")
    }

    #[test]
    fn payload_matches_the_agent_intake_shape() {
        // The events are already sorted by source type name, as `flush` sorts them: the event without a source type
        // name goes first, in the `api` group.
        let events = [
            EventD::new("plain", "body").with_timestamp(1_700_000_001u64),
            EventD::new("deploy", "release \"1\" rolled out")
                .with_timestamp(1_700_000_000u64)
                .with_priority(Priority::Low)
                .with_alert_type(AlertType::Error)
                .with_hostname(MetaString::from_static("host-a"))
                .with_aggregation_key(MetaString::from_static("deploy-key"))
                .with_source_type_name(MetaString::from_static("my-source"))
                .with_tags(tag_set(["team:core", "env:prod"])),
            EventD::new("second", "body")
                .with_timestamp(1_700_000_002u64)
                .with_source_type_name(MetaString::from_static("my-source")),
        ];

        let expected = concat!(
            r#"{"apiKey":"","events":{"#,
            r#""api":[{"msg_title":"plain","msg_text":"body","timestamp":1700000001,"priority":"normal","host":"","alert_type":"info"}],"#,
            r#""my-source":["#,
            r#"{"msg_title":"deploy","msg_text":"release \"1\" rolled out","timestamp":1700000000,"priority":"low","host":"host-a","tags":["env:prod","team:core"],"alert_type":"error","aggregation_key":"deploy-key","source_type_name":"my-source"},"#,
            r#"{"msg_title":"second","msg_text":"body","timestamp":1700000002,"priority":"normal","host":"","alert_type":"info","source_type_name":"my-source"}"#,
            r#"]},"internalHostname":"agent-host"}"#,
        );
        assert_eq!(expected, payload_of(&events));
    }

    #[test]
    fn agent_lifecycle_events_carry_their_event_type_last() {
        // The Agent's own events, such as `Agent Startup`, have an event type and no priority or alert type. The
        // Agent writes `event_type` after `source_type_name`.
        let events = [EventD::new("Agent Startup", "Version 7.87.0")
            .with_timestamp(1_700_000_000u64)
            .with_priority(None)
            .with_alert_type(None)
            .with_hostname(MetaString::from_static("host-a"))
            .with_source_type_name(MetaString::from_static("System"))
            .with_event_type(MetaString::from_static("Agent Startup"))];

        let expected = concat!(
            r#"{"apiKey":"","events":{"System":["#,
            r#"{"msg_title":"Agent Startup","msg_text":"Version 7.87.0","timestamp":1700000000,"host":"host-a","source_type_name":"System","event_type":"Agent Startup"}"#,
            r#"]},"internalHostname":"host-a"}"#,
        );
        let mut buf = Vec::new();
        let mut tags_deduplicator = ReusableDeduplicator::new();
        write_events_payload(&events, "host-a", &mut buf, &mut tags_deduplicator).expect("payload should encode");
        assert_eq!(expected, String::from_utf8(buf).expect("payload should be UTF-8"));
    }

    #[test]
    fn payload_sorts_and_deduplicates_tags_across_origin_tags() {
        // Event tags and origin tags are chained then deduplicated, so an overlapping tag is written only once.
        let events = [EventD::new("dedup", "body")
            .with_timestamp(1u64)
            .with_tags(tag_set(["team:core", "env:prod"]))
            .with_origin_tags(tag_set(["env:prod", "region:us"]))];

        let payload = payload_of(&events);
        assert!(
            payload.contains(r#""tags":["env:prod","region:us","team:core"]"#),
            "unexpected payload: {payload}"
        );
    }

    #[test]
    fn empty_payload_is_valid_json() {
        let payload = payload_of(&[]);
        assert_eq!(r#"{"apiKey":"","events":{},"internalHostname":"agent-host"}"#, payload);
        serde_json::from_str::<serde_json::Value>(&payload).expect("payload should be valid JSON");
    }

    #[tokio::test]
    async fn flush_sends_one_intake_payload_per_batch() {
        let context = BuildContext::test_encoder("events_intake");
        let mut dispatcher = PayloadsDispatcher::new(context.component_context().clone());
        dispatcher.add_output(OutputName::Default).unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        dispatcher.attach_sender_to_output(&OutputName::Default, tx).unwrap();

        let mut encoder = DatadogEventsConfiguration {
            max_payload_size: 4 * 1024 * 1024,
            max_uncompressed_payload_size: 4 * 1024 * 1024,
            compressor_kind: "zstd".to_string(),
            zstd_level: 3,
            log_payloads: false,
            internal_hostname: MetaString::from_static("agent-host"),
        }
        .build(context)
        .await
        .expect("events encoder should build");

        // A payload holds at most `MAX_EVENTS_PER_PAYLOAD` events: the next event asks for a flush.
        for i in 0..MAX_EVENTS_PER_PAYLOAD {
            let event = Event::EventD(EventD::new(format!("title {i}"), "text"));
            assert!(matches!(
                encoder.process_event(event).await.unwrap(),
                ProcessResult::Continue
            ));
        }
        let event = Event::EventD(EventD::new("one too many", "text"));
        assert!(matches!(
            encoder.process_event(event).await.unwrap(),
            ProcessResult::FlushRequired(_)
        ));

        assert_eq!(MAX_EVENTS_PER_PAYLOAD, encoder.flush(&dispatcher).await.unwrap());

        let payload = rx.try_recv().expect("one payload should be dispatched");
        assert!(rx.try_recv().is_err(), "only one payload should be dispatched");
        let (metadata, request) = payload
            .try_into_http_payload()
            .expect("payload should be HTTP")
            .into_parts();
        assert_eq!(MAX_EVENTS_PER_PAYLOAD, metadata.event_count());
        assert_eq!("/intake/", request.uri().path());
        assert_eq!("application/json", request.headers()[http::header::CONTENT_TYPE]);
    }

    #[tokio::test]
    async fn only_events_without_an_event_type_get_the_arrival_time() {
        let mut encoder = DatadogEventsConfiguration {
            max_payload_size: 4 * 1024 * 1024,
            max_uncompressed_payload_size: 4 * 1024 * 1024,
            compressor_kind: "zstd".to_string(),
            zstd_level: 3,
            log_payloads: false,
            internal_hostname: MetaString::from_static("agent-host"),
        }
        .build(BuildContext::test_encoder("events_timestamps"))
        .await
        .expect("events encoder should build");

        let plain = EventD::new("plain", "text");
        let shutdown = EventD::new("Agent Shutdown", "text").with_event_type(MetaString::from_static("Agent Shutdown"));
        for event in [plain, shutdown] {
            encoder.process_event(Event::EventD(event)).await.unwrap();
        }

        assert!(encoder.pending_events[0].timestamp().is_some());
        assert_eq!(None, encoder.pending_events[1].timestamp());
    }
}
