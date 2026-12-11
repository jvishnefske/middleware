# middleware — design

Transport-agnostic messaging for embedded Linux, microcontrollers and cloud
services. Application code targets one set of traits; the transport is chosen
by cargo feature.

## Architecture

- **Functional core** (`no_std`, no heap, always compiled): keys, transport
  traits, codecs, typed client, BLE framing and advertising encoders, gRPC
  framing and Istio header logic.
- **Imperative shell** (feature gated): Zenoh session, tonic channel/server,
  and the radio traits that a BLE stack binding implements.

Keys are `/`-separated paths. Zenoh uses them as key expressions, gRPC maps a
`Service/Method` key to `/Service/Method`, and BLE hashes the key to a GATT
characteristic UUID and a 16-bit advertising id.

## Requirements

### Core

- [x] C1 With no features the crate is `no_std`, allocation free and builds
  for `thumbv6m-none-eabi` — `cargo build --target thumbv6m-none-eabi`
  and `scripts/check-features.sh`.
- [x] C2 Keys are validated: non-empty, ≤128 bytes, no empty segments, only
  `[A-Za-z0-9_.-]` — `key::tests::rejects_malformed`,
  `key::tests::accepts_paths_and_grpc_names`.
- [x] C3 A two-segment key splits into gRPC service and method —
  `key::tests::service_method_requires_two_segments`.
- [x] C4 Receiving into a too-small buffer is an error, never a truncation —
  `transport::tests::sample_into_refuses_to_truncate`.
- [x] C5 Handler errors have stable one-byte wire codes —
  `transport::reqrep::tests::handler_error_codes_round_trip` (see K2).
- [x] C6 A typed client encodes requests and decodes responses through any
  codec and transport — `typed::tests::typed_request_encodes_and_decodes`,
  `typed::tests::typed_publish_then_recv`, `typed::tests::decode_failure_is_reported`.
- [x] C7 Codecs: raw bytes, postcard (no_std) and prost (protobuf) round trip
  and report undersized buffers — `codec::tests::raw_round_trip_and_errors`,
  `codec::postcard::tests::*`, `codec::prost::tests::*`.
- [x] C8 Subscriptions take a `KeyFilter` (exact key, or a segment-wise
  prefix: `app` selects `app`, `app/x`, `app/x/y`, never `apple`); runtime
  subscription is the `Subscribe` trait (Zenoh, gRPC bus, serial link,
  ESP-NOW; see C12) —
  `key::tests::filters_match_exact_and_segment_prefixes`,
  `tests/zenoh.rs`: `z6_prefix_subscription_delivers_app_x_but_not_apple`;
  `tests/grpc.rs`: `g5_prefix_subscription_delivers_app_x_but_not_apple`;
  `grpc::bus::tests::keyed_stream_prefix_selects_segments_not_apple`,
  `serial::link::tests::filtered_prefix_delivers_app_x_but_not_apple`.
- [x] C9 Samples carry `SampleMeta` (sender id, sequence) when the transport
  knows them; others report none —
  `tests/zenoh.rs`: `z7_no_self_delivery_and_sender_meta_present`,
  `z5_try_recv_is_none_when_empty_and_some_without_waiting`;
  `zenoh::wire::tests::publication_attachments_round_trip_and_v1_still_decodes`;
  `typed::tests::typed_try_recv_is_none_then_decodes_with_meta`;
  `serial::link::tests::try_recv_is_none_when_empty_and_some_without_waiting`
  (no meta); `g5_try_recv_is_none_when_empty_and_some_without_waiting` and
  `g8_samples_carry_the_publisher_and_self_delivery_is_refused` (sender
  only, see G8).
- [x] C10 Every subscriber has a non-blocking `try_recv` (`None` when
  nothing is queued, the sample otherwise, without awaiting), and every
  async method is cancel safe as stated in `transport`: a `recv` dropped
  before completion loses no sample —
  `z5_try_recv_is_none_when_empty_and_some_without_waiting`,
  `z8_cancelled_recv_loses_no_sample`,
  `g5_try_recv_is_none_when_empty_and_some_without_waiting`,
  `g6_cancelled_recv_loses_no_sample`,
  `serial::link::tests::try_recv_is_none_when_empty_and_some_without_waiting`,
  `serial::link::tests::cancelled_recv_keeps_partial_frame`,
  `serial::link::tests::cancelled_publish_is_completed_by_next_send`,
  `typed::tests::typed_try_recv_is_none_then_decodes_with_meta`.
- [x] C11 Each publisher states its `Limits` (largest key and payload) —
  `serial::link::tests::limits_admit_longest_key_with_largest_payload`
  (128-byte key + 891-byte payload fill one 1024-byte frame),
  `zenoh::tests::filters_map_to_key_expressions` (1 GiB − 1 KiB),
  `g7_limits_fit_tonic_default_message_size`,
  `g7_payload_at_limit_round_trips_through_subscription` (4 MiB − 140).
- [x] C12 Single-stream transports implement `Subscribe` with a subscriber
  that borrows the transport (`Subscriber<'a>`) and owns a copy of its
  filter (`KeyFilterBuf`, no heap), so the caller's key need not outlive
  it and the transport is usable again once the subscriber is dropped:
  the serial link (`serial::link::Filtered`, replacing
  `SerialLink::filtered`) and ESP-NOW (`espnow::EspNowSubscriber`, N13) —
  `serial::link::tests::c12_subscribe_borrows_the_link_and_owns_its_filter`,
  `serial::link::tests::c12_serial_link_is_usable_through_generic_subscribe`,
  `serial::link::tests::filtered_prefix_delivers_app_x_but_not_apple`,
  `espnow::tests::n13_transport_is_usable_through_generic_subscribe`.

### Feature isolation

- [x] F1 `ble` and `postcard` build for `thumbv6m-none-eabi` without `std` —
  `scripts/check-features.sh` (builds `ble`, `ble,postcard`, `postcard`, `serial`, `espnow`, `espnow,postcard`, `smbus`, `smbus,postcard` for `thumbv6m-none-eabi`, asserts `std` off; see SB16).
- [x] F2 `zenoh`, `grpc` and `istio` build on the host without pulling in the
  `ble` module —
  `scripts/check-features.sh` (builds `zenoh`, `grpc`, `grpc,istio`, `zenoh,grpc,istio,prost`, asserts `ble` off).
- [x] F3 Enabling a cloud feature never enables an embedded feature and vice
  versa (checked by `scripts/check-features.sh` via `cargo tree`) —
  `scripts/check-features.sh` (`cargo tree` shows no zenoh/tonic/tokio/hyper/h2 in embedded sets, no `ble` in cloud sets).

### BLE GATT (`ble`)

- [x] B1 Keys map to stable, distinct 128-bit characteristic UUIDs and 16-bit
  advertising ids in a fixed namespace, hashed with the shared
  `dedup::fnv1a64` — `ble::uuid::tests::*`.
- [x] B2 Messages larger than one ATT payload are fragmented and reassembled;
  out-of-order, duplicate or oversized fragments are rejected —
  `ble::frame::tests::*` (`large_message_is_fragmented_and_reassembled`, `out_of_order_fragment_is_rejected`, `duplicate_fragment_is_rejected`, `oversized_message_is_rejected`, `interleaved_and_inconsistent_fragments_are_rejected`, `malformed_fragments_are_rejected`), `ble::gatt::tests::responder_rejects_duplicate_fragment_then_recovers`, `responder_rejects_oversized_request_and_tells_requester`.
- [x] B3 The GATT server publishes as a notification on the key's
  characteristic; the GATT client's subscriber yields notifications received
  on it, at ATT MTU 23 and 247 —
  `ble::gatt::tests::publish_notifies_fragments_on_key_characteristic`, `subscribe_yields_notification_for_subscribed_key`, `subscribe_reports_small_buffer_and_bad_fragments`, `subscriber_drops_unrelated_events_up_to_a_bound`, `end_to_end_publish_subscribe_at_mtu_23_and_247`.
- [x] B4 Requests carry a correlation id; the response matching it is
  returned and stale responses are discarded. Handler errors reach the
  caller; the handler alone decides which keys exist (`NotFound`), with no
  second service list —
  `ble::gatt::tests::request_carries_correlation_id_and_discards_stale_responses`, `successive_requests_use_new_correlation_ids`, `handler_error_reaches_requester`, `responder_maps_failures_to_status_codes`, `end_to_end_request_at_mtu_23_and_247`.
- [x] B5 The radio is reached only through traits, so a host test drives the
  transport with an in-memory fake —
  all `ble::gatt::tests::*` drive `BleServer` / `BleClient` through the in-memory `ServerEnd` / `ClientEnd`; `att_mtu_is_range_checked`.
- [x] B6 Roles are separate traits: `GattServer` (notify, receive writes)
  and `GattClient` (write, receive notifications, non-blocking
  `try_receive`); `BleServer` implements `Publisher` + `Responder`,
  `BleClient` implements `Subscriber` + `Requester`, so no binding has to
  fail a call its role cannot make —
  `ble::gatt::tests::end_to_end_request_at_mtu_23_and_247`, `end_to_end_publish_subscribe_at_mtu_23_and_247` (fakes implement one role each).
- [x] B7 The ATT MTU is read per message from the connection, and fragments
  are capped by the const-generic buffer size `A` —
  `ble::gatt::tests::mtu_is_read_per_message_and_capped_by_buffer`.
- [x] B8 `serve_one` is cancel-safe: the partial request lives in the
  server, so a dropped call resumes; a disconnect, or fragment 0 of a new
  request id, discards a partial request; stray tails of abandoned or
  rejected requests are dropped instead of poisoning the next request —
  `ble::gatt::tests::serve_one_is_cancel_safe`, `disconnect_discards_partial_request`, `new_request_id_replaces_partial_request`, `responder_rejects_duplicate_fragment_then_recovers`.
- [x] B9 The client's `recv` is cancel-safe and loses no publication that
  completes during a request; `try_recv` returns without waiting; a
  disconnect discards a partial publication and fails a waiting request
  with `Disconnected`; a dropped request's late response is discarded —
  `ble::gatt::tests::recv_is_cancel_safe`, `publication_during_request_is_kept_for_recv`, `try_recv_returns_publications_without_waiting`, `disconnect_discards_partial_publication`, `requester_reports_small_buffer_link_errors_and_disconnect`, `dropped_request_late_response_is_discarded`.
- [x] B10 `Publisher::LIMITS` for the GATT server is the reassembly size `N`,
  bounded by the 16-bit length and 256 fragments at the minimum MTU —
  `ble::gatt::tests::publisher_limits_follow_reassembly_size`.
- [x] B11 A `BleServer` handler sees the connected peer's address as
  `RequestMeta::sender` when the binding reports it (`GattServer::peer`,
  default `None`, so existing bindings are unchanged); never a principal
  or a deadline —
  `ble::gatt::tests::b11_handler_sees_the_peer_address_as_sender`.

### BLE advertising (`ble`)

- [x] A1 A builder produces legacy advertising data (≤31 bytes): flags,
  complete or shortened local name, middleware service UUID, and manufacturer
  data. Data that does not fit is an error —
  `ble::advert::tests::builder_emits_all_fields`, `builder_uses_configured_company_id`, `long_name_is_shortened_or_rejected`, `oversized_fields_are_an_error`.
- [x] A2 Advertising data is parsed into AD structures; malformed lengths are
  rejected without panicking —
  `ble::advert::tests::parser_rejects_malformed_lengths`, `parser_stops_at_zero_padding`.
- [x] A3 Connectionless publish: a payload on a key is broadcast as
  manufacturer data `[short id][sequence][payload]`; `LIMITS` states the 21
  bytes the default template leaves and `max_payload` the room left by any
  template —
  `ble::advert::tests::publish_broadcasts_short_id_sequence_and_payload`, `publish_rejects_payload_that_does_not_fit`, `publisher_limits_match_the_template`.
- [x] A4 Scanning subscriber yields samples whose short id resolves to a
  subscribed key and drops repeated sequence numbers per (sender address,
  key), so two senders on one key never suppress each other; samples carry
  the sender and sequence in `SampleMeta` —
  `ble::advert::tests::scanning_subscriber_matches_keys_and_drops_repeats`, `dedup_is_per_sender`, `scanning_subscriber_errors`, `end_to_end_publish_to_scanning_subscriber`.
- [x] A5 Discovery: a scan report advertising the middleware service UUID is
  recognised as a middleware node, with its name —
  `ble::advert::tests::discovery_recognises_middleware_nodes`.
- [x] A6 `ShortIdTable` learns key texts at run time, resolves a short id to
  its key, and rejects a key whose short id is taken by another key
  (`Collision`) —
  `ble::advert::tests::short_id_table_learns_resolves_and_detects_collisions`.
- [x] A7 The advertising subscriber takes exact and prefix `KeyFilter`s,
  added or removed at run time and bounded by `K`; a prefix matches only
  learned keys, because adverts carry no key text —
  `ble::advert::tests::prefix_subscription_end_to_end`, `subscribe_key_is_atomic_and_bounded`.
- [x] A8 `Scanner::try_next_report` returns a queued report without waiting,
  and the subscriber's `try_recv` drains such reports, bounded per call —
  `ble::advert::tests::try_next_report_is_non_blocking`, `try_recv_drains_without_waiting`.
- [x] A9 An `Advertiser` may share the advertising set: a successful publish
  means accepted or queued, not on air, and a refusal does not advance the
  sequence; the publisher exposes the binding through `advertiser()` —
  `ble::advert::tests::queueing_advertiser_accepts_or_refuses`, `publisher_limits_match_the_template`.
- [x] A10 `AdvertisingSubscriber` bounds its learned keys (`K`) and its
  filters (`F`, default `K`) separately, and stores filters as owned
  `KeyFilterBuf`s, so a `KeyFilter` over a short-lived key or an owned
  `KeyFilterBuf` can be added and read back with `filters()` —
  `ble::advert::tests::key_and_filter_bounds_are_separate`, `filters_are_owned`.
- [x] A11 `ScanQueue` is a bounded, no-heap queue of scan reports: a radio
  callback pushes in place with `push_report(&mut self)` (newest wins when
  full, oversized data refused, both counted), a waiting `next_report` is
  woken by the push, and `try_next_report` pops without waiting —
  `ble::advert::tests::scan_queue_wakes_waiting_consumer`, `scan_queue_is_bounded_and_counts_drops`, `scan_queue_single_owner_pushes_in_place`.
- [x] A12 Receiving over a `ScanQueue` is cancel-safe: a dropped `recv` or
  `next_report` loses no report; producer and consumer can be split by the
  caller's own lock through `poll_report` —
  `ble::advert::tests::scan_queue_dropped_await_loses_no_report`, `scan_queue_splits_by_caller_lock`.
- [x] A13 `AdvertisingSubscriber` implements `Subscribe`: each subscription
  is a view borrowing the subscriber that delivers only its own filter's
  keys, without adding the filter to the subscriber —
  `ble::advert::tests::subscribe_hands_out_filtered_view`.
- [x] A14 The advertising publisher, subscriber, `ShortIdTable` and
  `ScanQueue` have `const fn` constructors and builders usable in `const`
  and `static` initialisers, and `Default` impls —
  `ble::advert::tests::defaults_and_const_builders`.
- [x] A15 `AdvertisingLink` joins a publisher and a subscriber into one
  `Publisher` + `Subscriber` and implements `Split` (K11). Samples report
  no gap (`SampleMeta::gap` is `None`): one sequence counts every key of a
  sender, so a jump seen through the scanner's keys is not a loss on them —
  `ble::advert::tests::k11_advertising_link_splits_into_publisher_and_subscriber`.

### ESP-NOW (`espnow`)

Broadcast transport ported from the conagotchi badge (`badge-mw`). One
ESP-NOW frame per publication: `MW` | version 1 | short id u16 LE | sequence
u8 | key length u8 | key | payload, at most 250 bytes.

- [x] N1 Frames have the v1 layout, round trip, and the largest key
  (64 bytes) with the largest payload (179 bytes) fills exactly one 250-byte
  ESP-NOW frame; the short id equals the BLE short id —
  `espnow::tests::n1_frame_round_trip_and_layout`, `n1_largest_frame_fits_espnow_v1`, `n1_short_id_is_fnv1a64_folded`.
- [x] N2 Oversized keys or payloads are refused before anything is sent and
  without consuming a sequence number; the transport advertises its limits
  as `Publisher::LIMITS` —
  `espnow::tests::n2_oversized_publications_are_refused`, `n2_limits_are_advertised`.
- [x] N3 Malformed `MW` frames are reported as frame errors; frames without
  the magic (other ESP-NOW users) are skipped —
  `espnow::tests::n3_malformed_frames_are_rejected`, `n3_malformed_mw_frame_is_an_error_foreign_frames_are_skipped`.
- [x] N4 Receivers select keys with `KeyFilter`s (exact or segment-wise
  prefix), added and removed at runtime in a fixed number of slots —
  `espnow::tests::n4_exact_and_prefix_filters_select_keys`, `n4_filters_change_at_runtime_and_are_bounded`.
- [x] N5 Repeats are dropped per (sender, key) with `dedup::SeenTable`, so
  two senders on one key never suppress each other —
  `espnow::tests::n5_duplicates_are_dropped_per_sender_and_key`.
- [x] N6 Samples carry `SampleMeta` with the sender (`SenderId::from_mac`)
  and the frame's sequence number —
  `espnow::tests::n6_samples_carry_sender_and_sequence`.
- [x] N7 Own frames are skipped and every receive call is bounded in frames
  (`MAX_IGNORED_FRAMES`) —
  `espnow::tests::n7_own_frames_are_skipped`, `n7_ignored_limit_bounds_recv_and_try_recv`.
- [x] N8 A sample that does not fit the caller's buffer is an error, never a
  truncation, and is kept for the next receive call —
  `espnow::tests::n8_buffer_too_small_keeps_the_sample`.
- [x] N9 `try_recv` returns a queued sample without waiting and `None` when
  the radio has none —
  `espnow::tests::n9_try_recv_returns_queued_samples_without_waiting`.
- [x] N10 Cancel safety: a dropped `recv` loses no sample; a dropped
  `publish` never makes the next message reuse its sequence number —
  `espnow::tests::n10_dropped_recv_loses_no_sample`, `n10_dropped_publish_never_reuses_a_sequence`.
- [x] N11 Publish to subscribe end to end over the in-memory radio —
  `espnow::tests::n11_end_to_end_publish_to_subscribe`.
- [x] N12 `espnow` and `espnow,postcard` build for `thumbv6m-none-eabi`
  without `std` or cloud dependencies — `scripts/check-features.sh`.
- [x] N13 `EspNowTransport` implements `Subscribe`: the `EspNowSubscriber`
  borrows the transport, owns its filter (a key over 64 bytes is refused
  with `KeyTooLong`) and selects with it instead of the filter slots, with
  own-address skipping and dedup unchanged; a kept sample stays kept until
  a receive whose filters select it —
  `espnow::tests::n13_subscribe_borrows_the_transport_with_its_own_filter`,
  `n13_transport_is_usable_through_generic_subscribe`,
  `n13_kept_sample_waits_for_a_receive_that_selects_it`.
- [x] N14 The kept-frame buffer is a const generic `P` (default
  `MAX_FRAME`, behaviour unchanged); `P = 0` shrinks the kept slot from
  258 to 8 bytes and a sample that does not fit the caller's buffer is
  then dropped rather than kept; `P > MAX_FRAME` does not compile —
  `espnow::tests::n14_keeping_is_optional_and_saves_a_frame_of_ram`,
  `n8_buffer_too_small_keeps_the_sample` (default `P`).
- [x] N15 Samples report no gap (`SampleMeta::gap` is `None`) even across
  a sequence jump: the sequence is per sender over all its keys (and the
  ESP base firmware numbers route chunks separately), so a receiver
  filtering some keys cannot tell a loss from the sender's other keys —
  `espnow::tests::n15_sequence_jumps_are_not_reported_as_gaps`.
- [x] N16 Over `RadioHalves` (an `EspNowSend` and an `EspNowReceive`,
  itself an `EspNowRadio`) the transport implements `Split`: `EspNowTx`
  publishes with the transport's sequence rule while `EspNowRx` receives
  with its filter slots, own address, dedup table and kept frame —
  `espnow::tests::k11_split_publishes_while_a_receive_waits`,
  `k11_split_rx_keeps_a_sample_that_did_not_fit`.

### Zenoh (`zenoh`)

- [x] Z1 Publish/subscribe round trip through a Zenoh session —
  `tests/zenoh.rs`: `z1_publish_subscribe_round_trip`,
  `z1_subscriber_buffer_too_small_is_error`.
- [x] Z2 Request is a Zenoh `get`; responder is a queryable running the pure
  handler — `z2_request_runs_handler_in_responder`,
  `z2_response_buffer_too_small_is_error`,
  `z2_request_without_responder_is_no_reply`,
  `zenoh::responder::tests::run_handler_splits_scratch_and_reports_errors`.
- [x] Z3 Handler errors are returned as Zenoh reply errors and surface to the
  requester — `z3_handler_error_surfaces_at_requester`,
  `z3_oversized_request_is_buffer_too_small_reply`,
  `zenoh::wire::tests::reply_error_payload_decodes_code_byte_and_sender`.
- [x] Z4 Tests open sessions with multicast scouting disabled and connect only
  to explicit loopback endpoints —
  `z4_two_sessions_over_explicit_loopback_endpoint`,
  `zenoh::tests::config_rejects_unescapable_endpoints`.
- [x] Z5 `try_recv` dequeues from the subscriber's FIFO without waiting —
  `z5_try_recv_is_none_when_empty_and_some_without_waiting`.
- [x] Z6 `Subscribe` maps `Exact(k)` to the key expression `k` and
  `Prefix(k)` to `k/**`, which Zenoh matches against `k` itself too —
  `z6_prefix_subscription_delivers_app_x_but_not_apple`,
  `zenoh::tests::filters_map_to_key_expressions`.
- [x] Z7 Publications carry an attachment (`mw`, kind, sender id hashed
  from the session's Zenoh id, sequence; since 0.5 also a stream id, 16
  bytes, see Z14; the 0.4 12-byte form still decodes) surfaced as
  `SampleMeta`; subscribers use `allowed_origin(Remote)`, so a session never
  receives its own publications (`with_local_delivery(true)` opts back in) —
  `z7_no_self_delivery_and_sender_meta_present`,
  `zenoh::wire::tests::publication_attachments_round_trip_and_v1_still_decodes`.
- [x] Z8 Cancelling `recv` loses no sample —
  `z8_cancelled_recv_loses_no_sample`.

The 0.5 additions (Z9–Z18). Unit tests are in `zenoh::{wire, subscriber,
responder, discovery}::tests`; the rest are in `tests/zenoh.rs`, which also
runs every conformance case over sessions joined on one loopback endpoint
with scouting off. All run under `--features zenoh`.

- [x] Z9 `request_with` honours `RequestOptions::timeout` as the Zenoh query
  timeout, falling back to the transport's default (`with_timeout`, 5 s);
  Zenoh's own `Timeout` error reply (from the querying session or the peer
  that routed the query) is not taken for a responder's error, so the call
  ends with `NoReply` —
  `z9_request_with_timeout_overrides_the_default`, `k_timeout_is_honoured`,
  `zenoh::wire::tests::reply_error_payload_decodes_code_byte_and_sender`.
- [x] Z10 A responder also declares the per-node queryable
  `@mw/node/<zid16>/<key>` feeding the same FIFO; `Target::Node(id)`
  queries it, so only that node answers; a node without a responder fails
  with `NoReply` at once (no queryable matches) —
  `z10_target_node_reaches_only_that_node`,
  `zenoh::wire::tests::node_and_service_keys`.
- [x] Z11 `Gather` is a `get` with `QueryTarget::All` and no consolidation:
  every responder's reply reaches the callback with the replier's
  `SenderId` (reply attachment, or the 8 bytes after the code in a reply
  error) and its result, bounded by `max_replies`, `Flow::Stop`, Zenoh
  finalising the query and the timeout —
  `k_gather_collects_every_responder`,
  `z11_gather_names_repliers_and_carries_their_errors`,
  `zenoh::wire::tests::query_and_reply_attachments_round_trip`.
- [x] Z12 Queries carry an attachment with the requester's sender id and
  its timeout (since 0.6 optionally followed by the trace extension, K18,
  K19); the handler sees them as `RequestMeta::sender` and
  `deadline_ms` (minus the time queued at the responder); `principal` is
  `None` (Zenoh authenticates no caller name); handler errors, including
  `Unavailable`, `DeadlineExceeded` and `Denied`, round trip —
  `k_handler_sees_caller_identity`, `k_handler_errors_round_trip`,
  `k_round_trip`,
  `zenoh::responder::tests::request_meta_carries_sender_and_remaining_deadline`.
- [x] Z13 `ZenohSubscriber::DELIVERY` is `Block` with per-sender order:
  Zenoh's FIFO handler blocks when full, the link stops being read and
  `publish` uses congestion control Block, so nothing is dropped and a
  publisher's samples arrive in order (caveats in `zenoh::subscriber`:
  head-of-line blocking, Zenoh closes a link blocked past
  `wait_before_close`); the FIFO depth is `with_queue_depth` (default 256) —
  `k_overload_matches_declared_delivery`,
  `zenoh::subscriber::tests::delivery_is_declared_block_in_order`.
- [x] Z14 Sequences are per key per transport value (a clone starts new
  streams) and the attachment names the stream, so `SampleMeta::gap` is
  exact for a subscriber to any subset of keys (`SeenTable::check_stream`;
  `None` for a stream's first sample) —
  `k_gap_is_reported`, `z14_gaps_are_per_key`,
  `zenoh::subscriber::tests::gaps_are_exact_per_sender_and_stream`,
  `zenoh::subscriber::tests::foreign_and_v1_attachments_report_no_gap`,
  `zenoh::wire::tests::stream_ids_separate_keys_and_origins`.
- [x] Z15 `ZenohDiscovery` announces a service as a record queryable plus a
  liveliness token on `@mw/svc/<kind>/<instance>` (record in the beacon
  encoding; node defaults to the announcing session) and browses with a
  liveliness subscriber with history: token appears → record fetched →
  `Up`; token gone (withdraw, session closed) → `Down` at once —
  `l_announce_then_withdraw`, `l_goodbye_removes_record_at_once`,
  `l_directory_expiry`,
  `z15_browse_sees_services_announced_before_it_with_the_announcer_as_node`,
  `z15_closing_the_announcer_session_is_down_and_try_next_does_not_wait`,
  `zenoh::discovery::tests::records_and_goodbyes_decode_from_their_keys`.
- [x] Z16 The Zenoh backend passes every conformance case of
  `tests/conformance.rs` (`ReqRepFixture`, `GatherFixture`,
  `PubSubFixture`, `DiscoveryFixture`) over loopback sessions —
  `tests/zenoh.rs`: `k_round_trip`, `k_timeout_is_honoured`,
  `k_handler_errors_round_trip`, `k_handler_sees_caller_identity`,
  `k_gather_collects_every_responder`,
  `k_overload_matches_declared_delivery`, `k_gap_is_reported`,
  `l_announce_then_withdraw`, `l_goodbye_removes_record_at_once`,
  `l_directory_expiry`.
- [x] Z17 Trust model: Zenoh session ids, attachments, tokens and
  queryables are self-asserted, so `Reply::sender`, `RequestMeta::sender`
  and `SampleMeta::sender` are the peer's claim. A `Target::Node(id)`
  request (and gather) accepts only replies whose replier id is `id`, so a
  peer squatting on `@mw/node/<zid16>/<key>` without claiming the id is
  ignored; one that also claims it is not detected. Authenticated identity
  needs Zenoh access control and authentication (router ACLs on
  `@mw/node/**`, `@mw/svc/**` and application keys), which the middleware
  does not configure —
  `z17_target_node_drops_replies_not_naming_the_node`,
  `zenoh::wire::tests::node_targets_accept_only_replies_naming_the_node`.
- [x] Z18 A browser's record fetch collects every reply until the query
  ends and keeps only successful replies on exactly the token's key whose
  record names the key's kind and instance; if two such records differ the
  service is refused (`ConflictingRecords`, no `Up`) instead of taking the
  first. The stable Zenoh API cannot tell which session owns a token, so a
  forger answering alone, or with identical bytes, is not detected (same
  trust model as Z17) —
  `z18_conflicting_service_records_are_refused`,
  `z18_records_for_another_service_are_ignored`,
  `zenoh::discovery::tests::differing_records_conflict_and_equal_ones_agree`,
  `zenoh::discovery::tests::records_must_name_the_token_kind_and_instance`.

The 0.6 router (Z19–Z22) lifts Z17/Z18 from "self-asserted" to
"authenticated connection, authorised key space" for sessions behind one
zenohd. `mw-service`'s `zenoh_router` renders the router from the
services' specs: a user/password credential per principal (the service's
Kubernetes name, `robot-<name>` for robots), `access_control` rules with
default deny, the router's Kubernetes manifests and a TLS route for robots
through the ingress gateway. The middleware's Zenoh backend itself still
configures no authentication. Unit tests are in `zenoh_router::{acl,
credentials, k8s}::tests` and `zenoh_router::tests`; the router itself
runs in process (zenoh 1.10, router mode, the rendered config on a
127.0.0.1 port) in `service/tests/zenoh_router.rs` *(mw-service)*.

- [x] Z19 Each principal's ACL is derived from its spec: it may `put` and
  `delete` on its `publishes` filters, declare subscribers on and receive
  publications from its `subscribes` filters, declare queryables and reply
  on its `serves` kinds (and their per-node keys `@mw/node/*/<kind>`),
  query its `calls` kinds, announce its `serves` kinds on
  `@mw/svc/<kind>/*`, and browse `@mw/svc/**`; nothing else (`sys/**`,
  the admin space `@/**`, other kinds' announcements) under default deny.
  The model evaluates rules as zenoh does (a rule key expression must
  include the message's), principals are sorted and unique, grants must be
  key filters. Against the in-process router: a declared put reaches the
  subscriber; undeclared puts (`app/other`, `sys/reboot`, a subscriber's
  forged put) are dropped at ingress; a subscription outside the grant gets
  nothing (egress); only a caller of `demo/echo` gets replies, and only
  from its server, never from a squatting queryable; a forged
  announcement of another principal's kind is refused, so browsers see
  the genuine record with no `ConflictingRecords` (Z18's forger) —
  `acl::tests::z19_a_service_publishes_its_declared_keys_only`,
  `z19_a_service_subscribes_within_its_declared_filters_only`,
  `z19_nobody_touches_sys_or_the_admin_space`,
  `z19_every_principal_can_browse_discovery`,
  `z19_only_the_server_of_a_kind_announces_and_answers_it`,
  `z19_model_is_sorted_and_refuses_bad_input`,
  `zenoh_router::tests::z19_principals_are_zenoh_services_and_robots`,
  `z19_principals_refuse_inconsistent_options`,
  `z19_config_is_deterministic_json5_zenoh_accepts`,
  `service/tests/zenoh_router.rs`:
  `z19_declared_puts_arrive_and_undeclared_puts_are_dropped`,
  `z19_only_callers_query_and_only_the_server_answers`,
  `z19_discovery_works_for_all_and_only_the_server_announces`
  *(mw-service)*.
- [x] Z20 Credentials: the file `MW_ZENOH_CREDENTIALS` names is one line
  `<user>:<password>` (the runner's format, MS10; the password 16–256
  bytes of visible ASCII), parsed strictly, rendered back identically and
  read by the runner's parser to the same user and password; passwords never appear in
  `Debug` or errors; the router's `usrpwd` dictionary is one
  `user:password` line per principal, sorted, without duplicates; one
  credential per principal is required (missing or unknown users are
  errors); Secrets are rendered separately from the committable output
  (`zenohd-auth` key `dictionary`, `zenoh-<user>` key `credentials`,
  none for robots). The in-process router refuses a wrong password, an
  unknown user and a client with no credentials, and admits the right
  ones —
  `credentials::tests::z20_credentials_file_round_trips_and_is_strict`,
  `z20_passwords_never_print`, `z20_dictionary_is_sorted_and_refuses_duplicates`,
  `z20_from_file_reads_and_reports_io`,
  `zenoh_router::tests::z20_render_router_needs_exactly_one_credential_per_principal`,
  `k8s::tests::z20_secrets_hold_the_dictionary_and_service_credentials_only`,
  `service/tests/zenoh_router.rs`:
  `z20_wrong_unknown_or_missing_credentials_are_refused` (clients use the
  runner's `run::zenoh::client_config`) *(mw-service)*.
- [x] Z21 The router's manifests in namespace `apps`: ServiceAccount
  `zenohd`; ConfigMap `zenohd-config` with the config; Deployment (one
  replica, `Recreate`, image `localhost/mw/zenohd` with
  `imagePullPolicy: Never`, `-c /etc/zenoh/config.json5`, the dictionary
  Secret mounted read-only, non-root, read-only root filesystem, no
  capabilities, seccomp `RuntimeDefault`, TCP probes on `zenoh`, a config
  hash annotation that rolls the pod); Service port `zenoh` 7447
  `appProtocol: tcp`; an ALLOW AuthorizationPolicy on port 7447 admitting
  exactly the principals of the services that use Zenoh, the ingress
  gateway (robots) and `infra.local/robot/*` —
  `k8s::tests::z21_authorization_policy_admits_exactly_the_zenoh_principals`,
  `z21_deployment_service_and_config_follow_the_contract` *(mw-service)*.
- [x] Z22 Robots reach the router through the ingress gateway's port
  15443 (NodePort 30443) on a separate Gateway server `apps/zenohd-robots`
  (protocol `TLS`, `ISTIO_MUTUAL`, host `zenoh.infra.local`) with a
  VirtualService `tcp` route to `zenohd.apps.svc.cluster.local:7447`; the
  lab's `https-robots` server is `HTTPS`, where Istio applies only `http`
  routes, so the robot selects this server by SNI `zenoh.infra.local`.
  `deploy/zenoh/` (`config.json5`, `zenohd.yaml`) is the output for
  `deploy/zenoh/router.yaml` and `deploy/zenoh/specs/`, regenerated with
  the `zenoh_router_manifests` example or `MW_BLESS=1` —
  `k8s::tests::z22_robot_route_is_an_sni_tls_server_with_a_tcp_route`,
  `service/tests/zenoh_router.rs`: `z22_deploy_zenoh_is_the_rendered_output`
  *(mw-service)*. Not yet verified on the lab: Istio merging the TLS
  server into the HTTPS server's port with SNI precedence (phase 3).
  Not covered by a test either: `scripts/check-zenoh-manifests.sh` runs
  kubeconform (`-strict`) on `deploy/zenoh/zenohd.yaml` by hand. Offline
  it checks the four kinds with a schema vendored in `deploy/schemas/`
  (MS14: ServiceAccount, Deployment, Service, AuthorizationPolicy) and
  skips ConfigMap, Gateway and VirtualService; `MW_SCHEMAS=online`
  (Kubernetes 1.33 and the datreeio CRD catalog) checks all seven.

#### Zenoh over WebSocket (`zenoh-ws`, WS…)

Zenoh 1.10 builds the `ws/` link by default, but its client dials plain
`ws://` to a resolved IP (`zenoh-link-ws` 1.10.1: no TLS, no path, the IP
in the `Host` header), so a session cannot reach a `ws/` listener behind a
TLS-terminating proxy that routes by host name (Traefik in the homelab).
The listener side works as is. `zenoh::wsbridge::WsBridge` (feature
`zenoh-ws`, host only, never implied by `zenoh`) closes the gap inside the
client process.

- [x] WS1 Framing: Zenoh's TCP link carries `[len u16 LE][batch]`, its WS
  link one binary message per batch with no prefix (`is_streamed() ==
  false`); the bridge turns each TCP batch into one binary message and back,
  refuses a message longer than 65535 bytes, and survives split reads and a
  clean close between frames —
  `zenoh::wsbridge::tests::ws1_framing_survives_split_reads_max_batches_and_close`.
- [x] WS2 The bridge listens on `tcp/127.0.0.1:<ephemeral>` (the session's
  locator) and dials `wss://host[:port]/path` per connection with rustls
  (webpki roots, or given roots), the host's SNI and `Host` header, and the
  path; `ws://` works without TLS; `connect_addr` dials an address instead
  of resolving the host (a LAN without hairpin NAT) while keeping the TLS
  name. A wrong root fails the TLS handshake and closes the session's link
  — `zenoh::wsbridge::tests::ws2_urls_parse`,
  `tests/zenoh_ws.rs`: `ws2_a_wrong_root_never_connects`.
- [x] WS3 End to end: a session listening on `ws/127.0.0.1:N` behind a
  local TLS-terminating proxy (self-signed for `updates.test`), and a
  client through the bridge: put (200 kB, several batches), subscribe both
  ways and get with a reply. The bridge sends no WebSocket pings (Zenoh's
  WS reader fails the link on any non-binary message); Zenoh's keep-alive
  keeps the link busy —
  `tests/zenoh_ws.rs`: `ws3_put_get_and_subscribe_through_wss_and_a_tls_proxy`.
- [ ] WS4 `zenoh_lite` over WebSocket on the boards (the same framing rule:
  one batch per binary message). Not built: boards talk to a LAN zenohd
  over TCP.

### Zenoh telemetry (`zenoh-otel`, OT…)

Debug channel trace, logs and metrics for running middleware, exported to a
Grafana stack over OTLP. The library records through the OpenTelemetry API
only (`zenoh::otel`), behind the feature `zenoh-otel`, which is **off by
default** and implied by no other feature; `tools/mw-otel` installs the
exporters and runs `mw-otel-bridge`, the Zenoh node that exports what the
boards (the EVKB over Ethernet, any host service) publish.

- [x] OT1 With `zenoh-otel` a publication, its delivery, a request and its
  handling are spans (`mw publish|deliver|request|handle <key>`, producer /
  consumer / client / server) with the key, sender, sequence, stream, gap
  and size as attributes; with `with_trace_context(true)` the delivery is
  the publication's child and the handling the request's child across two
  sessions, and a handler error marks both ends —
  `tests/zenoh_otel.rs`: `ot1_spans_and_metrics_cross_two_sessions` (OT1-OT4 checks in sequence: the providers are process globals).
- [x] OT2 The trace context crosses the wire only on request: attachment
  kind 3 (publication) is the kind 2 attachment followed by the 25-byte
  binary W3C trace context, written only with `with_trace_context(true)`;
  a query carries the requesting span in K18's query trace extension (the
  same 25 bytes; no separate traced query kind), the request span's
  context with `with_trace_context(true)`, else `RequestOptions::trace` as
  K18 has it, and a request span without a current span continues
  `RequestOptions::trace`; every decoder (host and `zenoh_lite`) reads
  sender, sequence, stream and deadline as before; an all-zero context is
  ignored; the context type is K17's `TraceParent` (its `traceparent` text
  round trip is K17's) —
  `zenoh::wire::tests::traced_publications_keep_their_header_and_carry_the_context`,
  `zenoh::wire::tests::traced_queries_carry_the_context_in_the_query_extension`,
  `tests/zenoh_otel.rs`: `ot1_spans_and_metrics_cross_two_sessions` (the
  untraced publication, and a plain transport's `RequestOptions::trace`
  parenting the request and handle spans).
- [x] OT3 Metrics `mw.zenoh.published`, `delivered`, `lost` (sequence gaps),
  `bytes` (in / out), `request.duration` and `handle.duration`, by key
  (and sender, outcome) — `ot1_spans_and_metrics_cross_two_sessions`.
- [x] OT4 `mw-otel-bridge` exports the boards' `sys/log` lines as OTLP log
  records (scope `mw.device`, sender, key, seq; control characters escaped),
  `mw.node.up` per node from `sys/info` rounds (chip, firmware, payload
  status), and the delivery spans and metrics of its subscriptions; by
  default it does not subscribe to raw sample streams (`mic/pcm`,
  `imu/raw`), which a board would then send —
  `mw_otel::tests::*`; run 2026-11-16 against a local OpenTelemetry Collector
  0.116.1 (file exporter) with `examples/fake_board.rs`: 61 + 12 + 6
  delivery spans, 7 `sys/info` request spans, the six log lines with their
  attributes, `mw.node.up` = 1 with the fake chip and firmware.
- [x] OT5 Without `zenoh-otel` nothing of OpenTelemetry is compiled in and
  the wire bytes are unchanged (16-byte publication attachment) —
  `scripts/check-features.sh` (OT5: no `opentelemetry` in `zenoh` or the
  full host set; `zenoh-otel` builds on the host and enables no embedded
  feature).
- [ ] OT6 The bridge's data in the shared Grafana (10.51.200.16): the
  dashboard `tools/mw-otel/grafana/middleware-debug.json` shows the EVKB's
  log, node and traffic panels. Open: that Grafana's service-account token
  is rejected (401), its Prometheus accepts OTLP but its proxy refuses
  writes from outside the cluster, and no Loki or Tempo was found there.

### gRPC (`grpc`)

- [x] G1 Unary request to key `Service/Method` is a gRPC call on
  `/Service/Method` carrying raw bytes (any protobuf codec on top) —
  `tests/grpc.rs`: `g1_unary_request_calls_service_method_with_raw_bytes`, `g1_non_service_method_key_is_rejected_before_sending`, `g1_reply_larger_than_buffer_is_an_error`, `g1_prost_codec_on_top_of_raw_bytes`; `grpc::client::tests::method_path_needs_two_segments`.
- [x] G2 A generic bus service provides publish (unary) and subscribe
  (server streaming) over gRPC —
  `g2_publish_reaches_matching_subscriber_only`, `g2_publish_without_subscribers_succeeds_and_small_buffer_fails`, `g2_bus_service_mounts_on_stock_tonic_router`, `grpc::bus::tests::publish_requires_valid_key_header`, `grpc::bus::tests::keyed_stream_filters_by_key`.
- [x] G3 Handler errors map to gRPC status codes and back —
  `g3_handler_errors_arrive_as_grpc_status_and_map_back`, `g3_request_larger_than_server_scratch_is_resource_exhausted`, `grpc::status::tests::handler_errors_round_trip_through_codes`, `grpc::status::tests::codes_map_back_to_handler_errors`.
- [x] G4 Tests run client and server in process on a loopback port —
  every `tests/grpc.rs` test binds `127.0.0.1:0`; `g4_responder_reports_closed_when_server_side_dropped`.
- [x] G5 `Subscribe` opens the bus stream for an exact or prefix filter
  (`mw-filter` metadata); the server filters with `KeyFilter::matches` and
  each stream item carries its key (`[key_len][key][payload]`, plus the
  sender for named clients, G8); `try_recv`
  polls the stream once without waiting —
  `g5_try_recv_is_none_when_empty_and_some_without_waiting`,
  `g5_prefix_subscription_delivers_app_x_but_not_apple`,
  `grpc::bus::tests::keyed_stream_prefix_selects_segments_not_apple`,
  `grpc::bus::tests::subscribe_rejects_unknown_filter_kind_and_bad_key`,
  `grpc::bus::tests::items_round_trip_and_reject_garbage`.
- [x] G6 Cancelling `recv` loses no sample — `g6_cancelled_recv_loses_no_sample`.
- [x] G7 `LIMITS` keep a publish body and its stream item within tonic's
  default 4 MiB message size — `g7_limits_fit_tonic_default_message_size`,
  `g7_payload_at_limit_round_trips_through_subscription`.
- [x] G8 Every `GrpcTransport` has a client id (`SenderId`, fresh per
  transport, settable with `with_client_id`, shared by clones) sent as
  `mw-client` metadata (16 hex digits) on publish and subscribe; the bus
  stamps it on the sample so delivered samples carry it in
  `SampleMeta.sender`, and, like Zenoh's `allowed_origin(Remote)`, does
  not deliver a client's own publications unless it subscribes with
  `mw-self: deliver` (`with_local_delivery(true)`); a malformed id or
  `mw-self` value is `INVALID_ARGUMENT` —
  `tests/grpc.rs`: `g8_samples_carry_the_publisher_and_self_delivery_is_refused`,
  `g8_local_delivery_and_shared_ids_follow_the_client_id`;
  `grpc::bus::tests::g8_bus_refuses_self_delivery_and_fills_the_sender`,
  `grpc::bus::tests::g8_client_ids_round_trip_as_hex_and_bad_ones_are_refused`,
  `grpc::client::tests::g8_fresh_client_ids_differ_and_ids_can_be_set`.
- [x] G9 Subscribers that send no `mw-client` (0.2 clients) keep the
  `[key_len][key][payload]` item format and receive every matching sample;
  named subscribers get `[key_len][key][sender_len][sender][payload]`
  (and 0.5 subscribers the gap too, G12), so `MAX_PAYLOAD` is 4 MiB − 140 —
  `grpc::bus::tests::g8_bus_refuses_self_delivery_and_fills_the_sender`
  (legacy stream), `grpc::bus::tests::g8_items_with_sender_round_trip_and_reject_garbage`,
  `g7_limits_fit_tonic_default_message_size`.
- [x] G10 The responder hands the handler the caller's `RequestMeta`:
  `sender` from `mw-client` (every `GrpcTransport` request now sends it),
  `deadline_ms` from `grpc-timeout` turned into a deadline on arrival and
  measured when `serve_one` runs the handler (rounded down, 0 once passed),
  and `principal` only from a configured `PrincipalSource` (default none:
  an `x-forwarded-client-cert` header is ignored) —
  `grpc::responder::tests::g10_call_meta_reads_client_timeout_and_only_trusted_principals`,
  `grpc::responder::tests::g10_remaining_ms_rounds_down_and_saturates`,
  `tests/grpc.rs`: `g10_handler_sees_client_id_and_deadline_but_no_untrusted_principal`.
- [x] G11 `request_with` writes `options.timeout` as `grpc-timeout`
  (`grpc::timeout::GrpcTimeout`, shared with `istio`) and bounds the call
  locally; expiry, and a server's own `CANCELLED` arriving after the
  deadline, are `DEADLINE_EXCEEDED`; a full responder queue and a refused
  connection are `UNAVAILABLE`; both map to the same `HandlerError` through a
  real in-process server —
  `g11_busy_responder_and_refused_connection_are_unavailable`,
  `k15_grpc_timeout_is_honoured`, `k15_grpc_handler_errors_round_trip`.
- [x] G12 A `GrpcSubscriber` queues `queue_depth` samples locally
  (`with_queue_depth`, a power of two, default 64) filled by a task reading
  the stream, drops the oldest when the application falls behind
  (`DELIVERY = DropOldest`, ordered), keeps a sample that did not fit the
  buffer for a retry, and reports in `SampleMeta::gap` the samples lost
  before each one, locally or to the bus's broadcast lag (`mw-gap: report`
  items carry a big-endian `u16` gap) —
  `g12_subscriber_queue_drops_oldest_and_reports_the_gap`,
  `grpc::bus::tests::g12_items_with_gap_round_trip_and_reject_garbage`,
  `grpc::bus::tests::g12_broadcast_lag_is_carried_by_the_next_item`,
  `k15_grpc_overload_matches_declared_delivery`, `k15_grpc_gap_is_reported`.
- [x] G13 `grpc.health.v1.Health` `Check` and `Watch`, protobuf
  hand-encoded on `RawCodec` (unknown fields skipped, malformed messages
  refused), served by `HealthService` (mounted with
  `GrpcServer::with_health`) and called with `HealthClient`; `Check` of an
  unknown name is `NOT_FOUND`, `Watch` sends the current status and then
  each change and ends with the announcer; `GrpcAnnouncer` implements
  `discovery::Announce` (announce → the kind `SERVING`, withdraw of its last
  instance → `NOT_SERVING`) —
  `grpc::health::tests::g13_health_messages_round_trip_and_skip_unknown_fields`,
  `grpc::health::tests::g13_malformed_health_messages_are_refused`,
  `grpc::health::tests::g13_health_table_is_a_bounded_value`,
  `grpc::health::tests::g13_announcer_serves_while_any_instance_is_announced`,
  `grpc::health::tests::g13_watch_stream_sends_current_then_changes_only`,
  `grpc::server::tests::bus_paths_are_recognised`,
  `tests/grpc.rs`: `g13_health_check_and_watch_over_loopback`.
- [x] G14 gRPC passes every conformance case of the traits it implements
  (`Requester`, `Gather` through `MeshClient`, `Publisher`/`Subscriber`,
  `Announce`/`Browse` through `GrpcAnnouncer` and `MeshBrowse`) over
  in-process servers on 127.0.0.1:0, the handler seeing sender, SPIFFE
  principal and deadline (the requester injects an Envoy-style XFCC
  header in place of the sidecar) — `tests/grpc.rs`
  `conformance_cases::k15_grpc_*` (ten cases) *(istio)*.

### Istio (`istio`)

- [x] I1 Builds the in-mesh authority `svc.ns.svc.cluster.local:port` —
  `grpc::istio::tests::mesh_authority_formats_cluster_dns`.
- [x] I2 Propagates `x-request-id`, W3C `traceparent`/`tracestate` and B3
  headers from an inbound request to outbound calls —
  `grpc::istio::tests::trace_context_extracts_and_injects_only_propagated_headers`, `grpc::istio::tests::interceptor_adds_trace_and_timeout`, `tests/grpc.rs`: `istio::i2_i5_interceptor_propagates_trace_and_channel_sets_mesh_authority`.
- [x] I3 Formats `grpc-timeout` deadlines per the gRPC spec —
  `grpc::istio::tests::grpc_timeout_picks_finest_unit_that_fits`.
- [x] I4 Classifies gRPC status codes as retriable using Istio's default
  `retryOn` set —
  `grpc::istio::tests::retriable_codes_match_istio_default_retry_on`.
- [x] I5 Plaintext h2c to the sidecar; mTLS is left to the mesh —
  `grpc::istio::tests::channel_builder_targets_sidecar_with_mesh_origin`, `istio::i2_i5_interceptor_propagates_trace_and_channel_sets_mesh_authority`.
- [x] I6 `istio::peer_principal` takes the caller's SPIFFE ID from Envoy's
  `x-forwarded-client-cert`: the first valid `URI=spiffe://…` of the last
  (closest) element, honouring quoting (`,` `;` `=` inside quotes, `\"`
  escapes) and refusing unbalanced quotes and non-SPIFFE URIs; the
  responder uses it only with `PrincipalSource::SidecarXfcc`, documented as
  sound only behind the sidecar that sets or sanitizes the header —
  `grpc::istio::tests::i6_peer_principal_takes_the_spiffe_uri_of_the_last_element`,
  `grpc::istio::tests::i6_quoted_separators_do_not_split_elements_or_pairs`,
  `grpc::istio::tests::i6_malformed_or_missing_principals_are_none`,
  `k15_grpc_handler_sees_sender_principal_and_deadline`.
- [x] I7 `mesh::MeshClient` routes requests to the endpoints of its kind in
  a `Directory` (each endpoint's `:authority` through the sidecar or
  directly, `MeshDialer`): `Target::Any` in turn, `Target::Node` to the
  endpoint naming that node, `UNAVAILABLE` at once when none does;
  `Gather` calls every endpoint concurrently, bounded by `max_replies`,
  `Flow::Stop` and the timeout (default 5 s), each `Reply.sender` the
  endpoint's node —
  `grpc::mesh::tests::i7_endpoint_authorities`,
  `grpc::mesh::tests::i7_targets_select_by_kind_and_node`,
  `grpc::mesh::tests::i7_node_target_without_endpoint_is_unavailable_at_once`,
  `tests/grpc.rs`: `mesh::i7_mesh_client_routes_by_node_and_gathers_every_endpoint`,
  `k15_grpc_gather_collects_every_responder`.
- [x] I8 `mesh::MeshBrowse<B: Browse>` reports an endpoint of `B` up only
  while its health `Watch` says `SERVING`, and down on any other status,
  when the watch ends or fails, and when `B` reports it down; at most `N`
  endpoints are tracked and an event leaves the table only once copied
  into the caller's buffer —
  `grpc::mesh::tests::i8_table_reports_up_only_while_serving_and_bounds_entries`,
  `grpc::mesh::tests::i8_status_errors_end_the_watch`,
  `tests/grpc.rs`: `mesh::i8_mesh_browse_reports_up_only_while_serving`,
  `mesh::i8_mesh_browse_reports_down_when_dns_withdraws`,
  `k15_grpc_announce_then_withdraw`, `k15_grpc_goodbye_removes_record_at_once`.
### mDNS service discovery (`mdns`)

`MdnsSocket` browses DNS-SD service types (`_service._tcp|_udp.domain`)
over mDNS; since 0.5 it does so as a `discovery::Browse` (L12), and the
`ServiceDiscovery` trait it had before the 0.5 release (never in a
released version) is gone. The message format is pure, always
built and lives in `dns::wire` since 0.5 (`mdns::wire` re-exports it); the
tokio socket is behind the `mdns` feature and queries as a one-shot querier
from an ephemeral port, so it coexists with a system mDNS daemon on port
5353. The D tests below kept their names when the codec moved. Since 0.5
`MdnsAnnouncer` (`mdns::announce`) is the responder side, a
`discovery::Announce`: the pure `announce::table::AnnounceTable` decides
probes, conflict renames, announcements, answers and goodbyes, and a thin
tokio shell sends them. Both sockets apply the origin policy of
`mdns::origin` (D11).

Since D19–D26 the shells are generic over two seams, `datagram::Datagram`
(one bound UDP socket) and `clock::Clock`: `MdnsSocket<S, N>` and
`MdnsAnnouncer<S, C, N>` with an `N`-byte buffer, built with feature
`mdns-core` (no_std, no heap). `mdns` adds the tokio instantiation
(`mdns::host::{TokioUdp, TokioClock}`) and the builders, and the bare
names default to it; `mdns-embassy` adds `mdns::embassy_seam`
(`EmbassyUdp`, `join_group`, `EmbassyClock`) for boards on embassy-net.

- [x] D1 Service types are validated (`_`-prefixed first label, `_tcp` or
  `_udp` second, ≥ 3 labels, labels ≤ 63 bytes, name ≤ 255 bytes) —
  `dns::wire::tests::service_types_are_validated`.
- [x] D2 A browse is one PTR question, class IN, with the caller's id, and
  is refused rather than truncated in a short buffer —
  `dns::wire::tests::query_encodes_one_ptr_question`.
- [x] D3 A response's PTR, SRV, TXT and A records, with compressed names, are
  joined into a resolved instance (label, host, port, address, TXT values,
  ASCII case ignored in names and TXT keys) —
  `dns::wire::tests::response_resolves_an_instance_from_compressed_records`,
  `dns::wire::tests::other_services_and_queries_yield_no_instances`.
- [x] D4 A PTR with TTL 0 is a goodbye; a PTR without its SRV is unresolved —
  `dns::wire::tests::goodbye_and_ptr_only_responses`.
- [x] D5 Malformed messages are errors, never panics or hangs: every
  truncation, pointer loops, reserved label types, bad RDATA lengths and
  names over 255 bytes — `dns::wire::tests::malformed_messages_are_errors`,
  `dns::wire::tests::write_text_refuses_to_truncate`.
- [x] D6 `MdnsSocket` sends the query to its destination with a fresh id per
  browse, skips queries and returns responses —
  `mdns::socket::host::tests::browse_sends_a_ptr_query_and_recv_resolves_the_answer`,
  `mdns::socket::host::tests::queries_are_skipped_and_ids_advance`.
- [x] D7 A response that does not fit the caller's buffer is an error and is
  kept for one more call (`MAX_SHORT_BUFFER_RETRIES`); if that call's
  buffer is too small too, the error is reported again and the response is
  dropped, so an oversized datagram never blocks the socket;
  `discard_kept` drops it at once; `try_recv` is `None` when nothing has
  arrived; a malformed datagram is an error and is dropped —
  `mdns::socket::host::tests::try_recv_is_none_when_empty_and_keeps_an_oversized_response`,
  `mdns::socket::host::tests::an_oversized_response_is_dropped_after_one_retry`,
  `mdns::socket::host::tests::malformed_datagrams_are_errors_then_dropped`.
- [x] D8 Every receive call is bounded in datagrams (`MAX_IGNORED_DATAGRAMS`)
  and a cancelled `recv` loses no response —
  `mdns::socket::host::tests::ignored_limit_bounds_try_recv`,
  `mdns::socket::host::tests::cancelled_recv_loses_no_response`.
- [x] D9 The pure core builds for `thumbv6m-none-eabi`; `mdns` enables `std`
  and no embedded feature — `scripts/check-features.sh`.
- [x] D10 Tests put no multicast traffic on the network: the socket is
  aimed at a loopback responder, and the announcer at a loopback browser or
  rival with an explicit destination (which also skips the group join) —
  `mdns::socket::host::tests::*`, `mdns::announce::host::tests::*`,
  `tests/mdns.rs` (the seam tests, `mdns::socket::tests::*` and
  `mdns::announce::tests::*`, use no socket at all).
- [x] D11 Origin validation (RFC 6762 §11): unless a destination was set
  explicitly, a datagram is accepted only from an on-link source (IPv4
  loopback, link-local, or a connected subnet read from `/proc/net/route`;
  IPv6 loopback or link-local), a response only from port 5353, and a
  one-shot querier accepts only responses carrying one of its last 8 query
  ids; refused datagrams are skipped like queries and the source of the
  last response is kept (`last_source`). The IP TTL 255 check is not done:
  it needs `unsafe` (socket2 has no `IP_RECVTTL` setter, and its `recvmsg`
  hands ancillary data back as `MaybeUninit` bytes) —
  `mdns::origin::tests::proc_net_route_yields_connected_subnets_only`,
  `mdns::origin::tests::on_link_sources_are_loopback_link_local_or_connected`,
  `mdns::origin::tests::responses_need_port_5353_and_an_outstanding_id_when_on_link`,
  `mdns::origin::tests::outstanding_keeps_the_last_ids`,
  `mdns::socket::host::tests::on_link_policy_refuses_wrong_port_and_unknown_ids`.
- [x] D12 No datagram wedges `Browse::next`: one that does not parse is
  skipped, an instance whose event cannot be built (label not UTF-8, host
  name too long) or needs more than `MAX_EVENT_LEN` (1024) bytes is
  skipped, and an event too large for the caller's buffer is kept for one
  retry and then skipped —
  `mdns::socket::host::tests::poison_datagrams_do_not_wedge_browse`.
- [x] D13 The announcer probes an instance name three times 250 ms apart
  (query type ANY, QU bit, proposed SRV and TXT in the authority section),
  then announces it twice 1 s apart (PTR, SRV, TXT, A/AAAA in the answer
  section, cache-flush on the unique records); `announce` returns after the
  first announcement, `step` sends the second; re-registering an announced
  instance re-announces without probing —
  `mdns::announce::table::tests::probes_three_times_then_announces_twice`,
  `mdns::announce::table::tests::re_registering_an_announced_instance_announces_without_probing`,
  `mdns::announce::host::tests::announces_after_probing_and_answers_a_browse`.
- [x] D14 A response carrying a record of the probed name with other data
  is a conflict: the instance is renamed `name (2)` … `name (9)` and probed
  again, and after 8 renames `announce` fails with
  `AnnounceError::Conflict`; our own records looped back are not
  conflicts —
  `mdns::announce::table::tests::a_conflict_while_probing_renames_and_probes_again`,
  `mdns::announce::table::tests::renames_fit_a_label`,
  `mdns::announce::host::tests::a_rival_answer_while_probing_renames_the_instance`.
- [x] D15 Announced instances answer PTR, SRV, TXT, A/AAAA (and ANY)
  queries: multicast by default, unicast to the source for QU questions,
  legacy unicast (id and question echoed, TTL ≤ 10 s, no cache-flush) for
  queries from a port other than 5353; PTRs the query lists as known
  answers with at least half the TTL are suppressed; probing instances and
  malformed queries get no answer —
  `mdns::announce::table::tests::announced_instances_answer_queries`,
  `mdns::announce::table::tests::known_answers_are_suppressed`.
- [x] D16 Withdraw sends a goodbye (PTR, SRV, TXT with TTL 0) for an
  announced instance and nothing for one still probing or unknown;
  registration refuses locators, `Local`, unspecified addresses, unmappable
  kinds and invalid labels, and holds at most `MAX_INSTANCES` (8) —
  `mdns::announce::table::tests::withdraw_sends_a_goodbye_only_once_announced`,
  `mdns::announce::table::tests::registration_is_validated_and_bounded`.
- [x] D17 On-link subnets come only from broadcast LAN interfaces: a
  `/proc/net/route` route counts only if its interface is up, broadcast-
  and multicast-capable and not point-to-point (`/sys/class/net/<if>/flags`;
  VPN, `tun` and WireGuard routes never count, nor routes of interfaces
  whose flags cannot be read) and its prefix is at least /8
  (`MIN_PREFIX_LEN`) —
  `mdns::origin::tests::proc_net_route_yields_connected_subnets_only`,
  `mdns::origin::tests::interface_flags_select_broadcast_lans`.
- [x] D18 A received datagram cannot stop the announcer: a reply to it that
  cannot be encoded or sent is dropped and counted (`dropped_replies`), and
  a reply is never unicast to port 0 or to an unspecified, multicast or
  broadcast source (limited or a known subnet's) —
  `mdns::origin::tests::replies_are_never_unicast_to_broadcast_multicast_or_port_0`,
  `mdns::announce::host::tests::replies_that_cannot_go_out_are_dropped_not_fatal`.
- [x] D19 The mDNS core (`mdns::origin` apart from the std-only
  `system_on_link`, `announce::table`, `MdnsError`, `MAX_TYPE_TEXT`) and
  the generic shells `MdnsSocket<S, N>` / `MdnsAnnouncer<S, C, N>` build
  with feature `mdns-core` for `thumbv6m-none-eabi`: no std, no heap, no
  tokio, no host feature. `mdns` enables `mdns-core`; `mdns-core` is
  neither an embedded nor a host feature and may appear in host sets. The
  core's modules are gated on `mdns-core`, never on `mdns` (only their
  `host` submodules are) — `scripts/check-features.sh`;
  `mdns::announce::table::tests::*`, `mdns::origin::tests::*`,
  `mdns::socket::tests::*` and `mdns::announce::tests::*` run under
  `--no-default-features --features mdns-core`.
- [x] D20 `datagram::Datagram` is the UDP seam: `send_to`, a cancel-safe
  `recv_from` returning `(n, SocketAddr)`, and `try_recv_from` returning
  `Ok(None)` when nothing is queued; a datagram longer than the buffer is
  truncated, never an error, so the shells pass a spare byte —
  `datagram::fake::tests::*`.
- [x] D21 `clock::Clock` is the crate's one clock trait; `zenoh_lite::Clock`
  re-exports it — `clock::tests::zenoh_lite_clock_is_the_shared_trait`.
- [x] D22 The tokio and socket2 instantiation is source compatible: the
  bare names `MdnsAnnouncer`, `MdnsSocket` and `MdnsError`, the builders
  (`MdnsAnnouncer::builder`, `MdnsSocket::builder`, every setter, the
  defaults and `build_on`) and `local_addr` keep their signatures and
  behaviour — `tests/mdns.rs` and `examples/discover_and_call.rs`
  unchanged, `mdns::announce::host::tests::*`, `mdns::socket::host::tests::*`.
- [x] D23 A shell buffer is `N` bytes; a datagram of `N` or more bytes is
  oversized and skipped by both shells (std `STD_BUF` = 9001, one over
  `MAX_MESSAGE_LEN`; boards `MCU_BUF` = 1500); a message of the
  announcer's own that does not fit is an error, never sent truncated —
  `mdns::socket::tests::fake_seam_skips_oversized_datagrams`,
  `mdns::announce::tests::fake_seam_ignores_oversized_datagrams`.
- [x] D24 The seam's error is carried, not flattened: `MdnsError::Io(S::Error)`
  for the shells' own receives, queries, probes, announcements and
  goodbyes (same text and `source()` as before for `io::Error`), while a
  reply to a received datagram that cannot be sent is dropped and counted
  (D18 through the seam) —
  `mdns::error::tests::io_carries_the_seam_error_with_its_text_and_source`,
  `mdns::socket::tests::fake_seam_carries_the_socket_error`,
  `mdns::announce::tests::fake_seam_send_errors_of_own_messages_are_io`,
  `mdns::announce::tests::fake_seam_send_errors_of_replies_are_counted_not_fatal`,
  `mdns::announce::tests::fake_seam_drops_and_counts_a_reply_to_port_zero`.
- [x] D25 The announcer's wait for the next datagram or timer is cancel
  safe and its time comes only from the `Clock`: the datagram is polled
  first, a dropped `step` loses no datagram, and on a virtual clock it
  probes at 0, 250 and 500 ms, announces at 750 ms and again at 1750 ms;
  it answers a legacy query by unicast and renames on a rival's answer
  through the seam —
  `mdns::announce::tests::fake_seam_probes_then_announces_on_the_clock`,
  `mdns::announce::tests::fake_seam_cancelled_step_loses_no_datagram`,
  `mdns::announce::tests::fake_seam_takes_a_ready_datagram_before_a_due_timer`,
  `mdns::announce::tests::fake_seam_answers_a_legacy_query_by_unicast`,
  `mdns::announce::tests::fake_seam_a_rival_answer_while_probing_renames_the_instance`,
  `mdns::race::tests::*`.
- [x] D26 The embassy seam (`mdns-embassy`, an embedded feature):
  `EmbassyUdp` binds with hop limit 255, is IPv4 only (a V6 destination is
  `EmbassyError::Ipv6Unsupported`), receives with truncation like UDP
  (through `recv_from_with`, never smoltcp's dropping `Truncated`), and the
  group is joined on the stack with `join_group`; it builds for
  `thumbv7em-none-eabihf` and `thumbv8m.main-none-eabihf` with no cloud
  dependency and no host feature — `mdns::embassy_seam::tests::*`,
  `scripts/check-features.sh`.
- [x] D41 Every middleware node announces itself with one shared record,
  `mdns::node` (feature `mdns-core`, `no_std`, no heap): kind `mw/node`
  (`_mw-node._tcp.local`), instance `<prefix>-<id as 16 lower-case hex
  digits>` (at most 63 bytes; the prefix lower-case letters, digits and
  hyphens), host `<instance>.local`, TTL 120 s, SRV port 0 when the node
  names no port; TXT `txtvers=1` first, then `id`, `chip`, `board` and,
  when known, `fw`, `sender` (the `@mw/node/<sender>` id) and `zenoh` (a
  locator), in that order. Parsing refuses another `txtvers`, a missing
  `id`, `chip` or `board` and ids that are not 16 lower-case hex digits,
  and ignores unknown keys; a record over the table's 192 TXT bytes is
  an encoding error, the RT1050's worst case fits —
  `mdns::node::tests::d41_*`, `scripts/check-features.sh`.
- [x] D44 The seam's follow-ups: `EmbassyClock` rounds a deadline up to the
  next tick (never early at a tick rate that is not a multiple of 1000;
  past `u64` ticks it never comes); the race consumes exactly its winner
  (a tie the first, the second never polled; a dropped race nothing) and
  a datagram queued as the timer falls due is answered once;
  `MdnsAnnouncer::set_on_link` moves the accepted subnet (the old one is
  refused), and `embassy_seam::subnet` turns a lease's CIDR into it
  (`None` below /8) —
  `mdns::embassy_seam::tests::deadlines_round_up_to_the_next_tick`,
  `mdns::embassy_seam::tests::subnets_come_from_the_interface_cidr`,
  `mdns::race::tests::*`,
  `mdns::announce::tests::fake_seam_a_datagram_queued_when_the_timer_is_due_is_handled_once`,
  `mdns::announce::tests::fake_seam_set_on_link_moves_the_accepted_subnet`.
- [x] D46 The responder's pure decisions are shared by every board,
  `mdns::responder` (feature `mdns-core`, `no_std`, no heap): a `Board`
  (instance prefix, TXT `chip` and `board`), an `Identity` (the node id,
  `<prefix>-<id>`, `<that>.local`; `None` when `node::label` or
  `node::host` refuses, so a prefix over 41 bytes), a `Locator`
  (`tcp/A.B.C.D:P`, at most 25 bytes), `Desired`, `plan` (announce on a
  new address, prefix or endpoint, withdraw when the address is gone,
  nothing otherwise), `txt` and `service`. A board firmware drives it
  through the `mdns-embassy` seam (the RT1050 and the RP boards still to
  come) — `mdns::responder::tests::d46_*`,
  `scripts/check-features.sh`.

### Transport contract 0.5 (K…)

The 0.5 core contract in `transport` (split into `transport::meta`,
`transport::pubsub` and `transport::reqrep`, re-exported from
`transport`): handlers take a `Request` with `RequestMeta`, requests take
`RequestOptions` (timeout, target), scatter/gather is `Gather`, every
subscriber declares its `Delivery`, samples report gaps, and `Split`
divides a link into halves. `tests/conformance.rs` holds generic cases
every backend runs; `tests/memory.rs` runs them against the in-process
backend `transport::memory` (feature `memory`, enabled for tests by the
crate's self dev-dependency). Tests marked *(feature)* run under
`cargo test --all-features` (or that feature), not the default gate.

- [x] K1 A `Handler` receives a `Request { key, body, meta }` and writes
  the response into the caller's buffer; closures of that shape are
  handlers (`handler_fn` fixes their argument types) —
  `transport::reqrep::tests::closures_are_handlers_and_see_meta`,
  `tests/memory.rs`: `k_round_trip`.
- [x] K2 `HandlerError` is non-exhaustive and adds `Unavailable` (code 6)
  and `DeadlineExceeded` (code 7); unknown codes map to `Internal`; gRPC maps
  them to and from `UNAVAILABLE` / `DEADLINE_EXCEEDED`, Zenoh carries the
  code byte —
  `transport::reqrep::tests::handler_error_codes_round_trip`,
  `grpc::status::tests::handler_errors_round_trip_through_codes` and
  `grpc::status::tests::codes_map_back_to_handler_errors` *(grpc)*,
  `zenoh::wire::tests::reply_error_payload_decodes_code_byte_and_sender` *(zenoh)*.
- [x] K3 `RequestOptions` (timeout, `Target::{Any, Node}`) builds with
  const methods and converts its timeout to a saturating millisecond
  deadline; `Requester::request` is `request_with` with
  `RequestOptions::DEFAULT` —
  `transport::reqrep::tests::request_options_build_and_convert_timeouts`,
  `transport::reqrep::tests::request_is_request_with_defaults`,
  `typed::tests::typed_request_with_passes_options`.
- [x] K4 `request_with` honours its timeout: with nobody serving it
  returns the backend's timeout error no earlier than the timeout and
  within the backend's slack —
  `tests/conformance/reqrep.rs`: `timeout_is_honoured`, run by
  `tests/memory.rs`: `k_timeout_is_honoured`;
  `transport::memory::tests::requests_reach_a_responder_with_meta_and_honour_timeouts`.
  Backends without a clock (serial link, BLE GATT client) document that
  the caller bounds the call; Zenoh passes it as the query timeout and
  gRPC as `grpc-timeout` plus a local deadline.
- [x] K5 `Unavailable`, `DeadlineExceeded` and `Denied` returned by a
  remote handler reach the requester as the same `HandlerError` —
  `tests/conformance/reqrep.rs`: `handler_errors_round_trip`, run by
  `tests/memory.rs`: `k_handler_errors_round_trip`.
- [x] K6 The handler sees the caller's `RequestMeta`: sender, the
  authenticated principal and the remaining deadline, as far as the backend
  knows them (the fixture declares what it provides) —
  `tests/conformance/reqrep.rs`: `handler_sees_caller_identity`, run by
  `tests/memory.rs`: `k_handler_sees_caller_identity`.
- [x] K7 `Gather::request_each` sends once and passes every reply to the
  callback, bounded by `max_replies`, `Flow::Stop` and time, and returns
  the number seen —
  `tests/conformance/reqrep.rs`: `gather_collects_every_responder`, run
  by `tests/memory.rs`: `k_gather_collects_every_responder`.
- [x] K8 Every `Subscriber` declares `DELIVERY` (`Overflow::{DropNewest,
  DropOldest, Block}`, per-sender order) and `LIMITS` as required
  constants, so a backend that omits them does not compile; every in-tree
  backend declares them (Zenoh: `Block`; serial since its inbox (S8),
  ESP-NOW, BLE GATT, BLE advertising: `DropNewest`; gRPC, memory:
  `DropOldest`); the
  declared behaviour holds under overload —
  `tests/conformance/pubsub.rs`: `overload_matches_declared_delivery`, run
  by `tests/memory.rs`: `k_overload_matches_declared_delivery`.
- [x] K9 `SampleMeta::gap` reports samples known lost before this one;
  `dedup::SeenTable::check` / `SeqCheck` compute it from 8-bit wrapping
  sequences per (sender, stream) (first, next with loss, repeat, behind) —
  `dedup::tests::gaps_are_computed_from_wrapping_sequences`,
  `tests/conformance/pubsub.rs`: `gap_is_reported`, run by
  `tests/memory.rs`: `k_gap_is_reported`.
- [x] K10 `Target::Node` reaches only that node's responder; with no
  responder on it the request fails at once —
  `transport::memory::tests::requests_reach_a_responder_with_meta_and_honour_timeouts`.
- [x] K11 `Split` divides a link into a `Publisher` half and a
  `Subscriber` half usable concurrently, each borrowing disjoint parts of
  the link (no shared ownership, no `RefCell`): the serial link over a
  `Duplex` (`SerialTx`, `SerialRx`), ESP-NOW over `RadioHalves`
  (`EspNowTx`, `EspNowRx`) and BLE advertising as an `AdvertisingLink`
  (`AdvertTx`, `AdvertRx`) —
  `serial::link::tests::k11_split_halves_publish_while_a_receive_waits`,
  `k11_split_rx_drains_the_inbox_first`, `tests/serial.rs`:
  `k11_serial_split_publishes_while_subscribed` *(serial)*;
  `espnow::tests::k11_split_publishes_while_a_receive_waits`,
  `k11_split_rx_keeps_a_sample_that_did_not_fit` *(espnow)*;
  `ble::advert::tests::k11_advertising_link_splits_into_publisher_and_subscriber`
  *(ble)*.
- [x] K12 A backend plugs into the conformance harness by implementing
  `ReqRepFixture`, `GatherFixture`, `PubSubFixture` and/or
  `DiscoveryFixture` and calling the generic cases (documented in
  `tests/conformance.rs`) — `tests/memory.rs` (all ten cases).
- [x] K13 The 0.5 contract (`transport::{meta, pubsub, reqrep}`) is
  `no_std`, heap free and always built; the memory backend needs
  `memory` (std) — `scripts/check-features.sh` (C1 and F2 sets).
- [x] K14 `typed::TypedHandler` adapts `Fn(&Req, &RequestMeta) ->
  Result<Resp, HandlerError>` into a `Handler` (undecodable request →
  `InvalidRequest`, oversized response → `BufferTooSmall`) —
  `typed::tests::typed_handler_decodes_calls_and_encodes`.
- [x] K15 Every backend passes every conformance case for the traits it
  implements, with caller identity carried where the transport
  authenticates it (Istio SPIFFE principal on gRPC):
  - memory: `tests/memory.rs`, all ten cases (`k_round_trip`,
    `k_timeout_is_honoured`, `k_handler_errors_round_trip`,
    `k_handler_sees_caller_identity`, `k_gather_collects_every_responder`,
    `k_overload_matches_declared_delivery`, `k_gap_is_reported`,
    `l_announce_then_withdraw`, `l_goodbye_removes_record_at_once`,
    `l_directory_expiry`);
  - Zenoh: `tests/zenoh.rs`, the same ten case names over loopback
    sessions *(zenoh)*;
  - gRPC: `tests/grpc.rs`, `conformance_cases::k15_grpc_round_trip`,
    `k15_grpc_timeout_is_honoured`, `k15_grpc_handler_errors_round_trip`,
    `k15_grpc_handler_sees_sender_principal_and_deadline` (SPIFFE ID from
    the sidecar's XFCC), `k15_grpc_gather_collects_every_responder`
    (`MeshClient`), `k15_grpc_overload_matches_declared_delivery`,
    `k15_grpc_gap_is_reported`, `k15_grpc_announce_then_withdraw` and
    `k15_grpc_goodbye_removes_record_at_once` (`GrpcAnnouncer` health
    behind `MeshBrowse`), `k15_grpc_directory_expiry` *(istio)*;
  - serial link (the in-memory fake link pair standing in for `mwctl`'s
    port): `tests/serial.rs`, `k15_serial_round_trip`,
    `k15_serial_timeout_is_honoured` (caller-side timer: the link has no
    clock), `k15_serial_handler_errors_round_trip`,
    `k15_serial_handler_sees_caller_identity`,
    `k15_serial_overload_matches_declared_delivery`,
    `k15_serial_gap_is_reported` (the link reports none),
    `k15_serial_announce_then_withdraw`,
    `k15_serial_goodbye_removes_record_at_once` (`PubSubDiscovery` over a
    split link), `k15_serial_directory_expiry`; no `Gather` (one peer)
    *(serial)*;
  - mDNS: `tests/mdns.rs`, `l_announce_then_withdraw`,
    `l_goodbye_removes_record_at_once`, `l_directory_expiry` (L14)
    *(mdns)*;
  - unicast DNS-SD: `tests/dns_sd.rs`, the same three (L16) *(dns-sd)*.

  ESP-NOW and BLE have no async fake in `tests/`; their contract points are
  covered by unit tests (K8, K11, N15, N16, A15, B11).
- [x] K16 One service kind is discovered and called across backends in one
  process on loopback: announced over Zenoh (two responder sessions) and
  mDNS (announcer aimed at a loopback browser, no multicast), listed by a
  stub cluster DNS server whose SRV glue points at gRPC servers serving
  health, browsed through `MeshBrowse<UnicastDnsSd>`; every event feeds one
  `Directory`; then Zenoh `request_with` with a timeout and `Target::Node`
  of the discovered node, a Zenoh gather of both responders, a gRPC
  `MeshClient` request and gather over the directory (three replies), and
  `Target::Node` on the mesh client failing `Unavailable` (no DNS-SD
  record names a node); withdrawals over each path empty their records.
  The example finishes in about a second and exits 0 —
  `examples/discover_and_call.rs`:
  `tests::discover_and_call_finds_and_calls_every_responder` (run by
  `cargo test --all-features`; the example declares `test = true`).

#### 0.6 additions: trace context (K17–K19)

Requests carry the caller's W3C trace context and Envoy request id, so a
trace stays one trace across every hop: `transport::trace` holds the pure
`TraceParent` and `RequestId` values, `RequestOptions` sends them and
`RequestMeta` delivers them. gRPC carries them as the `traceparent` and
`x-request-id` headers, Zenoh as an optional trailing field of the query
attachment, the memory backend in process; the serial link, BLE and ESP-NOW
carry none.

- [x] K17 `TraceParent` parses and formats W3C `traceparent` values with no
  heap: version `00` exactly 55 characters, future versions parsed by the
  version-00 rules and re-emitted as `00`, version `ff`, all-zero ids,
  uppercase and malformed values refused; `child` keeps the trace id and
  flags with a new span, `is_sampled` reads the flag. `RequestId` accepts
  1 to 64 bytes of visible ASCII only —
  `transport::trace::tests::k17_parses_and_formats_the_spec_examples`,
  `k17_rejects_invalid_values`, `k17_tolerates_future_versions`,
  `k17_new_and_child_refuse_zero_ids`,
  `k17_format_round_trips_every_byte_value`,
  `k17_request_ids_are_visible_ascii_up_to_64_bytes`.
- [x] K18 `RequestOptions::{trace, request_id}` (`with_trace`,
  `with_request_id`, `propagating`) reach the handler unchanged as
  `RequestMeta::{trace, request_id}` on every backend that can carry them:
  - core: `transport::meta::tests::k18_request_meta_builders_set_trace_and_request_id`,
    `transport::reqrep::tests::k18_request_options_carry_trace_and_request_id`;
  - conformance: `tests/conformance/reqrep.rs`: `trace_is_propagated`
    (fixture knob `PROPAGATES_TRACE`), run by `tests/memory.rs`:
    `k_trace_is_propagated`, `tests/grpc.rs`:
    `conformance_cases::k18_grpc_trace_is_propagated` *(istio)* and
    `tests/zenoh.rs`: `k_trace_is_propagated` *(zenoh)*;
  - gRPC: `grpc::trace::tests::k18_inject_then_extract_round_trips`,
    `grpc::responder::tests::k18_call_meta_reads_traceparent_and_request_id`,
    `grpc::istio::tests::k18_trace_context_exposes_the_typed_trace_and_request_id`
    (both names are in `PROPAGATED_HEADERS`), and the mesh client on a
    request and on every call of a gather, `tests/grpc.rs`:
    `mesh::k18_mesh_client_injects_trace_on_request_and_gather` *(istio)*;
  - Zenoh: `zenoh_wire::tests::k18_query_trace_extension_round_trips`
    (the always-built, no_std encodings; the extension is built in a
    fixed buffer, so the board client `zenoh_lite` sends it too),
    `zenoh::responder::tests::k18_request_meta_carries_trace_and_request_id`
    *(zenoh)*.
- [x] K19 Trace context never breaks what does not carry it: invalid
  header values are dropped, not forwarded; a Zenoh query without trace
  context sends exactly the 0.5 attachment, a 0.6 responder reads 0.5
  attachments, reserved flags and trailing bytes are ignored, and a
  malformed extension loses only the trace fields (a 0.5 responder's
  exact-length rule ignores the extended form entirely, so mixed fleets see
  full metadata at 0.5 responders only for untraced queries); the serial
  link delivers `None`; `zenoh_lite` reads both query forms and hands its
  handlers the trace but no request id (it would borrow the receive
  buffer) —
  `grpc::trace::tests::k19_invalid_header_values_are_dropped` *(grpc)*,
  `zenoh_wire::tests::k19_query_extension_is_compatible_both_ways`,
  `k19_malformed_extensions_keep_sender_and_deadline`,
  `zenoh_lite::client::tests::k19_lite_request_meta_reads_both_query_forms`
  *(zenoh-lite)*,
  `tests/serial.rs`: `k19_serial_trace_is_not_carried` (the
  `trace_is_propagated` case with `PROPAGATES_TRACE = false`) *(serial)*.
  BLE GATT and ESP-NOW build their `RequestMeta` from `RequestMeta::NONE`,
  so both fields are `None`; they have no async fake in `tests/` (as K15).

### Service discovery (L…)

`discovery` (always built, `no_std`, no heap): `Service` records of a
`ServiceKind` (a middleware key) at an `Endpoint`, the `Announce` /
`Browse` traits, the pure fixed-capacity `Directory`, and
`beacon::PubSubDiscovery`, discovery over any pub/sub transport with a
versioned `disc/<kind>` beacon. `dns::wire` is the DNS codec, now with an
encoder; `MdnsSocket` implements `Browse`.

- [x] L1 A kind maps to a DNS-SD type by a fixed reversible rule (`/` →
  `-`, lowercase letters and digits kept, anything else refused, ≤ 15
  characters with a letter, RFC 6335): `cam/jpeg` → `_cam-jpeg._tcp`
  (`.local` with the domain), and back —
  `discovery::record::tests::kinds_map_to_dns_sd_types_and_back`,
  `discovery::record::tests::unmappable_kinds_are_refused`.
- [x] L2 An announcement with TTL 0 is a `Down` event; events copy into a
  caller buffer and fail instead of truncating —
  `discovery::record::tests::events_follow_ttl_and_copy_into_buffers`.
- [x] L3 `Directory::observe` is a pure value transition reporting
  `Added`, `Refreshed`, `Updated`, `Removed` or `Ignored`; a goodbye (a
  `Down`, or `Up` with TTL 0) removes the record at once —
  `discovery::directory::tests::up_refresh_update_and_goodbye`,
  `tests/conformance/discovery.rs`: `goodbye_removes_record_at_once`, run
  by `tests/memory.rs`: `l_goodbye_removes_record_at_once`.
- [x] L4 Records expire exactly at their TTL (`expire`, `expired`,
  `next_expiry`) and are due for refresh at 80 % of it (`next_refresh`) —
  `discovery::directory::tests::records_expire_on_their_ttl_and_refresh_at_80_percent`,
  `tests/conformance/discovery.rs`: `directory_expiry`, run by
  `tests/memory.rs`: `l_directory_expiry`.
- [x] L5 The directory holds at most `N` records with bounded fields; a
  new record when full is `Full`, an over-long field `Rejected`, and no
  existing record is evicted —
  `discovery::directory::tests::capacity_and_bounds_are_enforced`.
- [x] L6 Beacon format version 1 round-trips every endpoint form, ignores
  trailing bytes (later versions append), refuses other versions, unknown
  flags or tags, bad strings and invalid TXT, and is never truncated;
  beacon keys are `disc/<kind>` —
  `discovery::beacon::tests::beacons_round_trip_every_endpoint`,
  `discovery::beacon::tests::malformed_beacons_are_refused`,
  `discovery::beacon::tests::beacon_keys_carry_the_kind`.
- [x] L7 `PubSubDiscovery` announces (and keeps up to `A` services),
  browses the filtered kinds, withdraws with a goodbye, and re-announces
  every half TTL driven by the pure `due` and the `tick` shell call —
  `discovery::beacon::tests::pubsub_discovery_announces_browses_and_reannounces`,
  `tests/conformance/discovery.rs`: `announce_then_withdraw`, run by
  `tests/memory.rs`: `l_announce_then_withdraw`.
- [x] L8 `dns::wire::MessageWriter` encodes PTR, SRV, TXT, A and AAAA
  records with name compression, keeps section order, and fails instead
  of truncating; every encoded record decodes back, and the DNS-SD join
  resolves it —
  `dns::wire::tests::every_record_type_round_trips_with_compression`,
  `dns::wire::tests::writer_refuses_to_truncate_and_keeps_section_order`.
- [x] L9 Queries for any type with the recursion-desired bit (unicast
  resolvers) encode correctly; text names with escapes and TXT entries are
  validated —
  `dns::wire::tests::unicast_queries_set_rd_and_any_type`,
  `dns::wire::tests::text_names_are_validated_and_unescaped`,
  `dns::wire::tests::txt_writer_builds_valid_rdata`.
- [x] L10 Parsing is bounded against hostile messages: more than
  `MAX_RECORDS` (64) resource records is `TooManyRecords` before any record
  is parsed, so the PTR × records join of `Response::instances` is at most
  64 × 64; the writer refuses to build such a message —
  `dns::wire::tests::records_over_the_cap_are_refused_before_parsing`.
- [x] L11 `discovery` and `dns::wire` are always built and `no_std` on
  `thumbv6m-none-eabi` — `scripts/check-features.sh` (C1 build and the
  check that their module declarations carry no cfg gate).
- [x] L12 `MdnsSocket` implements `Browse`: an exact kind is browsed as its
  DNS-SD type in `.local`, a prefix is refused, resolved instances are `Up`
  (socket address, or SRV host when no address record came), goodbyes are
  `Down`, and an event too large for the buffer is kept for one retry
  (D12) —
  `mdns::socket::tests::browse_maps_the_kind_and_reports_up_then_down`,
  `mdns::socket::tests::browse_reports_an_unaddressed_instance_by_host`
  *(mdns)*.
- [x] L13 `typed::TypedBrowser` decodes a service's description from its
  TXT entry `m=<bytes>` with a codec (`typed::encode_txt` writes it) —
  `typed::tests::typed_browser_decodes_txt_descriptions`.
- [ ] L14 *(phase 2)* An mDNS announcer (`Announce` on `MdnsSocket`) and
  a unicast DNS-SD resolver (`dns::unicast`, feature `dns-sd`) pass the
  discovery conformance cases on loopback.
  - [x] mDNS half: `MdnsAnnouncer` (the `Announce` side, a type of its own
    rather than `MdnsSocket`) announcing to an `MdnsSocket` browser over
    loopback passes every discovery case — `tests/mdns.rs`
    (`l_announce_then_withdraw`, `l_goodbye_removes_record_at_once`,
    `l_directory_expiry`) *(mdns)*.
- [x] L15 `dns-sd` enables `std` and no embedded feature, and no embedded
  feature set enables it (or any host feature) —
  `scripts/check-features.sh`.
- [x] L16 *(the unicast half of L14)* `dns::unicast::UnicastDnsSd`
  (feature `dns-sd`) passes the discovery conformance cases on loopback,
  against a stub DNS server whose fixture table the announcer edits —
  `tests/dns_sd.rs`: `l_announce_then_withdraw`,
  `l_goodbye_removes_record_at_once`, `l_directory_expiry` *(dns-sd)*.
- [x] L17 `ResolvConf::parse` reads `nameserver` (at most 3, numeric IPv6
  scope), `search` / `domain` (last wins, at most 6), `options ndots`,
  `timeout`, `attempts` (clamped) and ignores comments and malformed lines;
  a pod's namespace and cluster domain come from its search list —
  `dns::unicast::resolv::tests::kubernetes_pod_configuration`,
  `dns::unicast::resolv::tests::variants_comments_limits_and_malformed_lines`
  *(dns-sd)*.
- [x] L18 `ServiceMap` maps up to `M` kinds to a Service, namespace and
  port name, validated as Kubernetes does (RFC 1123 labels, IANA port
  names), and builds `_<port>._tcp.<service>.<namespace>.svc.<domain>`
  (cluster domain configurable, default `cluster.local`, every name ≤ 253
  bytes) —
  `dns::unicast::map::tests::srv_names_follow_the_kubernetes_dns_schema`,
  `dns::unicast::map::tests::invalid_parts_are_refused` *(dns-sd)*.
- [x] L19 A reply is accepted only from the queried nameserver's address,
  with the query's id and exactly its question; anything else is skipped
  (a spoofed pod is never reported), and with only mismatched replies the
  query times out after its attempts. A reply with TC is
  `UnicastError::Truncated` (no TCP fallback); an error code is
  `UnicastError::Answer`; neither changes the endpoints already reported —
  `dns::unicast::answer::tests::only_the_matching_reply_is_accepted`,
  `tests/dns_sd.rs`: `mismatched_ids_and_spoofed_sources_are_ignored`,
  `truncated_and_failed_replies_are_errors_that_keep_endpoints`
  *(dns-sd)*.
- [x] L20 Queries carry RD, an EDNS(0) OPT record for 1232 bytes
  (`MessageWriter::edns`) and a fresh id per query and attempt; each
  attempt waits at most the timeout —
  `dns::wire::tests::edns_opt_is_written_and_decoded`, `tests/dns_sd.rs`:
  `targets_without_glue_are_resolved_with_a_then_aaaa`,
  `mismatched_ids_and_spoofed_sources_are_ignored` *(dns-sd)*.
- [x] L21 Each SRV owned by the query name is one endpoint named by its
  target's first label (one per pod of a headless Service); A/AAAA glue in
  the reply gives `Endpoint::Socket`, else the target is resolved with A,
  then AAAA, and without an address it is `Endpoint::Host`; the TTL is the
  smallest used; NXDOMAIN or no SRV is an empty set, not an error —
  `dns::unicast::answer::tests::headless_srv_answer_with_glue`,
  `dns::unicast::answer::tests::response_codes_and_empty_answers`,
  `dns::unicast::answer::tests::address_answers_take_the_first_of_each_family`,
  `tests/dns_sd.rs`: `targets_without_glue_are_resolved_with_a_then_aaaa`,
  `nxdomain_is_an_empty_service` *(dns-sd)*.
- [x] L22 The pure `Tracker` turns successive answers into `Down` events
  for vanished instances, then `Up` for new or changed ones; an unchanged
  instance is silent until 80 % of the TTL it was last reported with has
  passed, then reported again so a `Directory` fed with the events keeps
  it; TTL 0 is reported as 1 s; capacity and over-long records are counted,
  not reported —
  `dns::unicast::tracker::tests::answers_become_up_and_down_diffs`,
  `dns::unicast::tracker::tests::duplicates_ttl_zero_and_capacity`,
  `dns::unicast::tracker::tests::unchanged_instances_are_refreshed_before_a_directory_expires_them`,
  `tests/dns_sd.rs`: `headless_service_pods_come_and_go_across_ttl_expiries`
  (2 → 3 → 1 pods) *(dns-sd)*.
- [x] L23 Re-resolution is due at 80 % of the smallest resolved TTL (the
  `Directory::next_refresh` rule), after empty answers and failures at
  fixed intervals, all clamped to the `Schedule`'s bounds —
  `dns::unicast::tracker::tests::re_resolution_is_due_at_80_percent_of_the_ttl_clamped`,
  `tests/dns_sd.rs`: `headless_service_pods_come_and_go_across_ttl_expiries`
  *(dns-sd)*.
- [x] L24 `UnicastDnsSd::browse` takes an exact kind or a prefix and
  browses every mapped kind it selects (none is `Unmapped`); `next` before
  `browse` is `NotBrowsing`; the nameserver is the builder's or the
  resolver configuration's first —
  `tests/dns_sd.rs`: `browse_selects_mapped_kinds_by_prefix`,
  `nameserver_from_the_resolver_configuration` *(dns-sd)*.
- [x] L25 Transaction entropy against off-path cache poisoning (RFC 5452):
  every attempt of every query is sent from a new socket on a fresh
  ephemeral port, and its id comes from the operating system's CSPRNG
  (`dns::unicast::query_id`, `getrandom`), with no generator state kept in
  the process —
  `tests/dns_sd.rs`: `targets_without_glue_are_resolved_with_a_then_aaaa`
  (distinct source port and id per query), `query_ids_come_from_the_os_csprng`
  *(dns-sd)*.
- [x] L26 A flood of bogus datagrams cannot suppress or poison a
  resolution: each query socket is connected to the nameserver, so the
  kernel drops other sources, and skipped datagrams never end an attempt;
  only its deadline does —
  `tests/dns_sd.rs`: `a_flood_of_bogus_replies_does_not_suppress_or_poison_resolution`
  (200 wrong-id replies from the nameserver's address and 200 bogus-pod
  replies from another port, one attempt),
  `mismatched_ids_and_spoofed_sources_are_ignored` *(dns-sd)*.

### Mesh service runner (`mw-service`, MS…)

The workspace crate `service/` (package `mw-service`, std) turns handlers
into a deployable mesh service: `Service::builder(name)` declares what the
service serves, calls, admits, publishes and subscribes to; the same
declarations become its Kubernetes manifests (`--print-manifests`), so code
and deployment configuration cannot drift. The pure parts are the
`ServiceSpec` (serializable, deterministic), the environment parser
`Config::from_env`, the `Lifecycle` state machine and the per-request
`Ctx`; the runner is the thin I/O shell around them. Handlers implement the
async `ServiceHandler` (every plain `Handler` is one), because a mesh
handler often awaits a downstream call, which a synchronous `Handler`
cannot do without stalling its serve loop. Tests marked *(mw-service)* run
under `cargo test -p mw-service` and `cargo test --workspace`.

0.6 is built in phases: phase 1 defines the API and implements MS1–MS5;
later phases implement the runner (MS6–MS10, with MS20–MS23), the
manifests (MS11–MS15, with MS30–MS34), the ops CLI (MS16) and the
end-to-end run on the lab cluster (MS17), each checking its items here.

- [x] MS1 `Service::builder(name)` records `serve`, `serve_typed` (through
  `typed::TypedHandler`), `calls`, `allow_callers`, `publishes`,
  `subscribes`, `replicas`, `resources`, `drain_grace` and `port`, in
  declaration order, into a `ServiceSpec`; `build` validates the whole
  spec (the name maps to an RFC 1123 Kubernetes name, kinds are
  `Service/Method` keys, nothing is both served and called, callers are
  SPIFFE IDs, filters are keys or `key/**`, no duplicates, replicas ≥ 1,
  resources non-zero with requests within limits, drain grace ≤ 10 min,
  port ≠ 0); the spec serializes deterministically to YAML and back; the
  command line selects run, `--print-spec` or `--print-manifests
  [--namespace NS] [--image REF]` and refuses anything else —
  `builder::tests::ms1_builder_records_every_declaration_in_order`,
  `ms1_build_validates_the_whole_spec`, `ms1_serve_typed_wraps_typed_handler`,
  `spec::tests::ms1_names_map_to_k8s_labels`,
  `ms1_filters_parse_exact_and_prefix`,
  `ms1_validate_accepts_a_full_spec_and_reports_each_rule`,
  `ms1_resources_render_as_kubernetes_quantities`,
  `ms1_yaml_is_deterministic_and_round_trips`,
  `run::tests::ms1_command_line_parses_each_command`,
  `ms1_command_line_errors`, `ms1_print_spec_writes_the_yaml`,
  `ms1_run_with_checks_the_service_map_first`
  *(mw-service)*.
- [x] MS2 `Config::from_env` parses `MW_PORT`, `POD_NAMESPACE`, `POD_NAME`,
  `OTEL_EXPORTER_OTLP_ENDPOINT`, `MW_ZENOH_ROUTER`, `MW_ZENOH_CREDENTIALS`,
  `MW_SERVICE_MAP` (`kind=service.namespace:port_name,...` into a
  `dns::unicast::ServiceMap`) and `MW_DRAIN_GRACE_MS` through a lookup
  function, purely; unset or empty is `None`, a malformed value is a typed
  error naming the variable, a kind mapped twice is an error; the
  overrides apply over the spec and `unmapped_calls` lists called kinds
  without a route —
  `config::tests::ms2_nothing_set_is_the_default`,
  `ms2_parses_every_variable`, `ms2_malformed_values_name_the_variable`,
  `ms2_service_map_entries_are_validated`,
  `ms2_overrides_and_unmapped_calls` *(mw-service)*.
- [x] MS3 `Lifecycle::on(self, event, now)` is a pure state machine
  `Starting → Serving → Draining { since, drain_grace } → Stopped`: ready
  sets health `SERVING`; SIGTERM while serving sets `NOT_SERVING` and keeps
  answering; a tick once the drain grace has passed stops accepting and
  exits cleanly; a second termination, or termination before serving, stops
  at once; a failure stops from any live state with `NOT_SERVING` and a
  failed outcome; `Stopped` is final —
  `lifecycle::tests::ms3_sigterm_reports_not_serving_then_drains_for_the_grace_then_stops`,
  `ms3_second_terminate_or_terminate_before_serving_stops_at_once`,
  `ms3_failure_stops_from_every_live_state`,
  `ms3_monotonic_arithmetic_saturates` *(mw-service)*.
- [x] MS4 Handlers get a `Ctx`: the caller's `RequestMeta`, this handler's
  span (`server_trace`: a child of the caller's trace, or a new sampled
  root), the caller's request id and deadline, `client(kind)` for declared
  dependencies only (a `Downstream`, `Requester` + `Gather`, filling unset
  options with that span, the request id and the time left), and
  `publisher()` refusing undeclared keys. `ServiceHandler` is async with a
  `Send` future; every plain `Handler` is one, and a downstream crate can
  implement it for its own types. A call through `Ctx::client` over gRPC
  on loopback arrives with the same trace id, this span as parent, the
  request id and a deadline within the caller's —
  `ctx::tests::ms4_server_trace_continues_or_starts_a_trace`,
  `ms4_downstream_fills_unset_options_from_the_request`,
  `ms4_ctx_exposes_meta_trace_and_declared_clients_only`,
  `ms4_plain_handlers_and_async_handlers_box_alike`,
  `service/tests/ctx.rs`:
  `ms4_ctx_client_continues_trace_request_id_and_deadline_downstream`,
  `ms4_builder_takes_plain_and_async_handlers` *(mw-service)*.
- [x] MS5 `mw-service` enables exactly `middleware`'s host features `grpc`,
  `istio`, `dns-sd` and `zenoh`; no embedded feature set pulls in
  `mw-service`, tracing, OpenTelemetry or the YAML crate, and the embedded
  core does not depend on it; OpenTelemetry's OTLP exporter uses the same
  tonic 0.14 as `middleware` — `scripts/check-features.sh` (block "MS5",
  and those crates in `CLOUD_CRATES` for every F1 set).
- [x] MS6 `Service::run_with` serves: binds h2c on `0.0.0.0:<port>`, runs a
  `GrpcServer` with health and a responder taking the principal from the
  sidecar (`PrincipalSource::SidecarXfcc`), one serve loop per served kind
  calling its handler with a `Ctx`, reports `SERVING` once every loop is
  up, enforces `allow_callers` in process as well, and drives `Lifecycle`
  from SIGTERM/SIGINT or the shutdown future through drain to exit.
  Health starts `NOT_SERVING`; an unlisted or unidentified caller is
  `PERMISSION_DENIED` before routing, an unserved key `UNIMPLEMENTED`;
  kinds run concurrently, each kind one call at a time (its handler is
  `&mut self`) with a bounded queue (full: `UNAVAILABLE`); the caller's
  deadline bounds the handler; on shutdown health turns `NOT_SERVING` at
  once, calls are answered through the drain grace, the call in flight
  completes, then the server stops accepting, open health watches end
  and the run returns `Ok` within the stop bound —
  `service/tests/runner.rs`:
  `ms6_serves_admitted_callers_and_drains_on_shutdown`;
  `run::serve::tests::ms6_route_checks_callers_then_kinds`,
  `ms6_shell_performs_health_stop_and_exit_in_order`,
  `run::options::tests::ms6_options_default_and_override`,
  `run::tests::ms1_run_with_checks_the_service_map_first`;
  `grpc::responder::tests::ms6_next_call_hands_over_an_owned_call_answered_later`
  *(mw-service; the last in `middleware`)*.
- [x] MS7 Structured JSON logs on stdout; with
  `OTEL_EXPORTER_OTLP_ENDPOINT`, OTLP/gRPC trace export with resource
  `service.name`, `k8s.namespace.name`, `k8s.pod.name`; one server span per
  request whose parent is `RequestMeta::trace` and whose id is
  `Ctx::trace`. The span (kind server) carries `rpc.system`,
  `rpc.service`, `rpc.method`, `mw.kind`, and `mw.principal` /
  `mw.request_id` when present, ends with status error when the handler
  fails, and is flushed at shutdown within a bound; without an endpoint
  handlers still get a span context continuing the inbound trace —
  `service/tests/runner.rs`: `ms7_server_spans_reach_the_otlp_collector`
  (an in-process OTLP `TraceService` on 127.0.0.1);
  `run::telemetry::tests::ms7_resource_and_span_attributes`,
  `ms7_without_export_spans_still_continue_the_trace` *(mw-service)*.
- [x] MS8 Each `calls` kind gets `MeshBrowse<UnicastDnsSd>` over its
  `MW_SERVICE_MAP` route feeding a `Directory` and a `MeshClient` through
  the sidecar, lent to handlers in `Links`. One background task per kind
  publishes directory snapshots that each serve loop's own `Links` takes
  between requests; endpoints are dialled directly (Istio's traffic
  capture puts the sidecar in the path). Two echo pods behind a stub
  cluster DNS are gathered, called round robin and, when one drains,
  dropped from the caller's directory before it stops; a call through
  `ctx.client` continues the trace (echo's parent is the caller's server
  span) — `service/tests/runner.rs`:
  `ms8_m9_calls_discover_pods_by_dns_and_target_them_by_node`;
  `ctx::tests::ms8_links_take_new_directories_per_kind` *(mw-service)*.
- [x] MS9 Each pod reports its `SenderId` in an `mw-node` response header on
  health `Check`, recorded by `MeshBrowse`, so `Target::Node` works for
  DNS-discovered endpoints. The header is 16 lowercase hex digits, also
  on `Watch` replies (which `MeshBrowse` opens); the id is the FNV-1a hash
  of `<POD_NAMESPACE>/<POD_NAME>`, fresh per run without a pod name; a
  node id the browser itself reports wins —
  `service/tests/runner.rs`:
  `ms8_m9_calls_discover_pods_by_dns_and_target_them_by_node`,
  `ms6_serves_admitted_callers_and_drains_on_shutdown`;
  `run::node::tests::ms9_node_id_hashes_the_pod_identity` *(mw-service)*;
  `grpc::health::tests::ms9_node_header_value_is_sixteen_lowercase_hex_digits`,
  `ms9_check_and_watch_replies_carry_the_node_header`, `tests/grpc.rs`:
  `mesh::ms9_mesh_browse_records_the_node_header_as_the_endpoint_node`
  *(middleware, features `grpc`, `istio`)*.
- [x] MS10 A service that publishes or subscribes opens a Zenoh client
  session to `MW_ZENOH_ROUTER` with the credentials in
  `MW_ZENOH_CREDENTIALS`; subscriptions follow `subscribes`.
  Runner side: client mode, no scouting, a bounded connect; no router
  configured is an error at start; the credentials file is one
  `user:password` line (zenohd's `usrpwd` dictionary format), never
  echoed; wrong credentials fail the start; `ctx.publisher()` publishes
  only declared keys; `on_sample` hooks receive their filter's samples
  (a bare `subscribes` only declares) —
  `service/tests/runner.rs`:
  `ms10_zenoh_session_authenticates_publishes_and_subscribes` (an
  in-process Zenoh router with a `usrpwd` dictionary on 127.0.0.1);
  `run::zenoh::tests::ms10_credentials_file_is_one_user_password_line`,
  `ms10_router_is_required_only_when_the_spec_uses_zenoh`,
  `ms10_client_config_sets_mode_router_and_credentials`,
  `builder::tests::ms10_on_sample_declares_the_subscription_and_keeps_the_hook`
  *(mw-service)*. Router and ACLs: Z19–Z21.
  *Owners: phase 2A (session), phase 2D (router and ACLs, Z19–Z21).*
- [x] MS11 `--print-manifests` renders, from typed serde objects, a
  ServiceAccount (no token automount), Service `<name>` and headless
  Service `<name>-pods` (port `grpc`, `appProtocol: grpc`), and a
  Deployment. The Deployment has the pod label
  `sidecar.istio.io/inject: "true"` and no SPIRE annotation, because the
  lab's istiod injects the `spire` template by default. Its `grpc` startup,
  readiness and liveness probes are on the service port with
  `service: ""`. Its `terminationGracePeriodSeconds` is the drain grace
  rounded up plus 10 s. It carries the `Config` environment (`MW_PORT`,
  `POD_NAMESPACE` / `POD_NAME` from the downward API,
  `OTEL_EXPORTER_OTLP_ENDPOINT`, `MW_SERVICE_MAP`, and with pub/sub
  `MW_ZENOH_ROUTER` / `MW_ZENOH_CREDENTIALS`). Its security context is
  uid/gid 65532, non-root, read-only root, no privilege escalation, every
  capability dropped and seccomp `RuntimeDefault`. Labels are
  `app.kubernetes.io/{name,instance,version,managed-by}`, `app` and
  `version`; the selector uses only `app.kubernetes.io/{name,instance}`. —
  `service/tests/manifest.rs`: `ms11_objects_and_deployment_contract`;
  `manifest::tests::ms11_pure_helpers` *(mw-service)*.
- [x] MS12 The manifests include an `ALLOW` AuthorizationPolicy whose
  `from.source.principals` are `allow_callers` without `spiffe://`. An
  empty list renders no rules, an `ALLOW` policy matching nothing, which
  admits no caller. Kubelet probes need no rule: they are rewritten to
  pilot-agent (port 15020, `sidecar.istio.io/rewriteAppHTTPProbers`),
  which calls the app over loopback, so they never pass Envoy's inbound
  authorization. There is a DestinationRule `ISTIO_MUTUAL` for each
  Service FQDN, and a PodDisruptionBudget `minAvailable: 1` only when
  `replicas > 1`. —
  `service/tests/manifest.rs`:
  `ms12_authorization_policy_destination_rules_and_pdb` *(mw-service)*.
- [x] MS13 Snapshot tests pin the rendered manifests of three fixtures
  (`demo-echo`, `demo-caller`, `mw-gateway`) byte for byte against
  `service/tests/golden/*.yaml`, rendered through `Service::execute`
  (`MW_UPDATE_GOLDEN=1` rewrites them) —
  `service/tests/manifest.rs`: `ms13_goldens_match_byte_for_byte`
  *(mw-service)*.
- [x] MS14 The manifests validate offline with `kubeconform -strict`
  against vendored Kubernetes 1.31 (standalone-strict) and Istio
  `security.istio.io/v1` / `networking.istio.io/v1` schemas in
  `deploy/schemas/` (sources in its README). No SPIRE object is rendered,
  so no SPIRE schema is needed. — `scripts/check-manifests.sh`.
- [x] MS15 Every `calls` kind has a `MW_SERVICE_MAP` entry in the rendered
  environment. The entry parses with `config::parse_service_map` and
  targets the callee's own headless Service, namespace and port name, so
  the SRV name is `_grpc._tcp.<callee>-pods.<ns>.svc.cluster.local`. Every
  rendered principal is an `allow_callers` SPIFFE ID converted to Istio's
  form. `render` runs the rendered environment through `Config::from_env`
  and refuses what the runner would refuse. —
  `service/tests/manifest.rs`:
  `ms15_service_map_targets_the_callees_headless_service`,
  `ms15_every_rendered_principal_is_a_converted_spiffe_id`,
  `ms33_options_and_names_are_checked` *(mw-service)*.
- [x] MS30 `--print-manifests` takes `--namespace`, `--image`,
  `--pull-policy Always|IfNotPresent|Never` (default `IfNotPresent`),
  `--otlp URL` (default the lab's Alloy),
  `--zenoh-router LOCATOR` (default `tcp/zenohd.<ns>.svc.cluster.local:7447`),
  `--app-version V` (default the image tag, else `unversioned`) and the
  repeatable `--route KIND=SERVICE[.NS]`. Each takes a value and may be
  given once (except `--route`); a malformed value is
  `ArgsError::InvalidValue`; any of them without `--print-manifests` is
  refused. The output is exactly `manifest::render`. —
  `run::tests::ms30_print_manifests_takes_every_option`,
  `ms30_print_manifests_writes_the_rendered_stream` *(mw-service)*.
- [x] MS31 A service that publishes or subscribes mounts the Secret
  `zenoh-<name>` (key `credentials`, mode 0440, not optional, read-only at
  `/var/run/mw/zenoh/`) with
  `MW_ZENOH_CREDENTIALS=/var/run/mw/zenoh/credentials`. `--route`
  overrides a callee's Service and namespace. The pod annotation
  `proxy.istio.io/config` holds the application until the proxy starts,
  and sets the sidecar's `terminationDrainDuration` and
  `MINIMUM_DRAIN_DURATION` to the drain grace rounded up plus 2 s, with
  `EXIT_ON_ZERO_ACTIVE_CONNECTIONS`, so Envoy outlives the app's drain
  inside the termination grace. The liveness threshold covers the whole
  termination grace, so a draining pod is not killed for `NOT_SERVING`. —
  `service/tests/manifest.rs`: `ms31_zenoh_secret_mount_routes_and_overrides`;
  `manifest::tests::ms11_pure_helpers` *(mw-service)*.
- [x] MS32 Over 400 generated service and callee names, every rendered
  object name, ServiceAccount and Secret name is an RFC 1123 label, and
  every label value is a valid Kubernetes label value. A name is refused
  only when the spec is invalid or a `<name>` exceeds 58 bytes, leaving
  room for `-pods`. — `service/tests/manifest.rs`:
  `ms32_generated_names_render_only_valid_names_and_labels` *(mw-service)*.
- [x] MS33 `render` refuses, with a typed error, an over-long name, a
  namespace that is not a label, a malformed image or version, a route for
  an uncalled kind, a duplicate or malformed route, and an environment the
  runner's `Config` would reject (a bad OTLP URL or Zenoh locator, or more
  than 16 callees) — `service/tests/manifest.rs`:
  `ms33_options_and_names_are_checked` *(mw-service)*.
- [x] MS34 The vendored schemas match their recorded checksums, and
  kubeconform refuses a misspelt field in the core and in the Istio
  schemas (strictness is verified, not assumed) —
  `scripts/check-manifests.sh`.
- [ ] MS16 The ops CLI `mw` (`tools/mw`) builds, loads, applies, inspects
  and traces services from a pure, unit-tested command plan. The plan and
  the executor against fake programs are covered (MS60–MS66, below); this
  stays open until the commands have run against the lab cluster (MS17).
  *Owner: phase 2F (CLI).*
- [ ] MS17 The end-to-end run on the lab cluster asserts identity, gather,
  deadline, trace, drain, Zenoh ACL and gateway discovery, and collects
  logs. *Owners: phase 3 (e2e), on images from phase 2C (nix).*
- [x] MS20 `grpc::GrpcResponder::next_call` hands out each queued unary
  call as an owned `PendingCall` (key, body, `RequestMeta` measured at a
  given instant, deadline, whether the client still waits) that another
  task answers with `reply` (a `HandlerError` becomes its status) or
  `reply_status`; this is how the runner serves async handlers —
  `grpc::responder::tests::ms6_next_call_hands_over_an_owned_call_answered_later`
  *(middleware, feature `grpc`)*.
- [x] MS21 `Service::run_with_options` takes `RunOptions`: an already bound
  listener, the discovery nameserver and schedule, the downstream dialer
  (default: direct, 2 s connect timeout), the stop bound (default 5 s)
  and `without_sidecar` (no principal, no in-process caller check, for
  loopback tests) — `run::options::tests::ms6_options_default_and_override`,
  and every test of `service/tests/runner.rs` *(mw-service)*.
- [x] MS22 `ServiceBuilder::on_sample(filter, hook)` declares the
  subscription like `subscribes` and keeps a synchronous hook the runner
  calls with every sample of the filter, in order —
  `builder::tests::ms10_on_sample_declares_the_subscription_and_keeps_the_hook`,
  `service/tests/runner.rs`:
  `ms10_zenoh_session_authenticates_publishes_and_subscribes`
  *(mw-service)*.
- [x] MS23 The reference services `service/examples/demo_echo.rs`
  (`demo/echo`: pod, authenticated caller, trace id and body; three
  replicas; admits `demo-caller`) and `service/examples/demo_caller.rs`
  (`demo/hello`: one echo, a gather across the echo pods with their node
  ids, or a `Target::Node` call) build and their pure parts are tested —
  `demo_echo` `tests::answers_pod_caller_trace_and_body`, `demo_caller`
  `tests::body_selects_gather_node_or_any`,
  `spec_declares_the_dependency_and_callers` *(mw-service examples)*.

#### Ops CLI `mw` (MS60–MS69)

`tools/mw` (package `mw`, std; it links neither `middleware` nor
`mw-service`, which is only a dev-dependency for the credential contract
test) is the cluster counterpart of `mwctl`. It takes a binary's name to
be its service's Kubernetes name (`app.kubernetes.io/name`, the
Deployment and the Zenoh user). A command and the environment (`MW_*` variables,
whether the cached lab kubeconfig exists, the clock) are planned purely
into typed steps that carry their exact argument vectors; a thin executor
runs them. Tests marked *(mw)* run under `cargo test -p mw`; none contacts
a cluster, node or network service (the executor tests shadow ssh, scp
and helm with stand-ins that fail).

- [x] MS60 Every command (`build`, `load`, `apply`, `zenoh apply`,
  `status`, `logs`, `down`, `trace`, `robot enroll`) has its plan pinned
  by a unit test, and every name that reaches an argument vector is
  validated first (RFC 1123 labels, tags, selectors, hosts that cannot be
  read as options). `zenoh apply` passes `--namespace` to `mw-service`'s
  `zenoh_router_manifests` example, which takes it in every mode —
  `tools/mw/src/plan.rs`: the `ms60_*` tests, including
  `ms60_names_are_validated_before_reaching_argv` and
  `ms60_a_missing_kubeconfig_is_fetched_first` *(mw)*;
  `service/examples/zenoh_router_manifests.rs`:
  `tests::ms60_namespace_is_taken_with_every_mode` *(mw-service example)*.
- [x] MS61 `mw trace` tells a trace id from a request id, builds Tempo's
  `/api/traces/<id>` and `/api/search` (logfmt tag, percent-encoded,
  bounded window) URLs, parses Tempo's OTLP JSON shapes and prints a span
  tree whose walk terminates on cycles and orphans —
  `tools/mw/src/tempo.rs`: `ms61_queries_are_told_apart`, `ms61_urls`,
  `ms61_search_response_gives_trace_ids`,
  `ms61_fixture_trace_renders_as_a_tree` (hand-written fixture
  `tools/mw/tests/fixtures/tempo-trace.json`),
  `ms61_other_tempo_shapes_parse`, `ms61_cycles_and_orphans_terminate`
  *(mw)*.
- [x] MS62 `mw robot enroll` parses the lab's `robot-join` output (token,
  ports, SPIFFE bundle) while ignoring other lines, and renders the robot
  module's `/var/lib/mw-robot/` contract (MS44): `join-token` mode 0600,
  `bundle.spiffe`, and `robot.env` with only keys `nix/robot.nix` reads
  (`MW_ROBOT_NAME`, `MW_SPIRE_SERVER_ADDRESS`, `MW_GATEWAY_ADDRESS`,
  `MW_GATEWAY_PORT`, `MW_GATEWAY_SNI`, `MW_ZENOH_GATEWAY_PORT`,
  `MW_ZENOH_SNI`), which include all six server settings the module
  requires at service start (JC14), so an image with no server built in
  runs once enrolled. The addresses come from `MW_LAB_NODES` and the two
  host names from `MW_GATEWAY_SNI` and `MW_ZENOH_SNI` in `mw`'s
  environment; none has a default (JC8). A SPIRE port other than the
  module's 30081 is refused, since the image cannot be told it at run
  time — `tools/mw/src/robot.rs`:
  `ms62_parses_the_lab_output_with_extra_lines`,
  `ms62_tolerates_other_ports_bare_tokens_and_no_header`,
  `ms62_rejects_missing_token_or_bundle`,
  `ms62_files_follow_the_robot_dir_contract` *(mw)*.
- [x] MS63 `mw zenoh apply` renders, in `mw-service`'s credential format
  (MS10, MS31, Z19), the router's dictionary Secret `zenohd-auth` (key
  `dictionary`, one `user:password` line per service, sorted by user) and
  one `zenoh-<svc>` Secret (key `credentials`, the line `user:password`)
  per service, from 192-bit hex passwords. The dictionary holds exactly
  the services named, so every Zenoh service is named each time; robot
  users are not provisioned — `tools/mw/src/zenoh.rs`:
  `ms63_passwords_are_hex`,
  `ms63_secrets_hold_the_sorted_dictionary_and_per_service_credentials`
  *(mw)*; `tools/mw/tests/exec.rs`:
  `ms66_zenoh_passwords_reach_only_kubectl` parses each Secret with
  `zenoh_router::credentials::Credentials::parse` and rebuilds the
  dictionary with `credentials::dictionary` *(mw)*.
- [x] MS64 `mw --dry-run` prints every command's plan and runs nothing:
  with an empty `PATH` every command succeeds and writes no file; usage
  and planning errors exit 2 — `tools/mw/tests/dry_run.rs`:
  `ms64_every_command_dry_runs_without_side_effects`,
  `ms64_usage_and_plan_errors_exit_2` *(mw)*.
- [x] MS65 The executor runs each step as a program with an argument
  vector (no shell), pipes a source's output to `kubectl apply -f -` only
  after the source succeeded, and stops at the first failing step —
  `tools/mw/tests/exec.rs` (fake nix, kubectl, cargo, just and curl on
  `PATH`, failing ssh, scp and helm): `ms65_steps_run_as_argv_and_pipe_manifests`,
  `ms65_the_first_failure_stops_the_run` *(mw)*.
- [x] MS66 Generated Zenoh passwords reach only kubectl's standard input
  (never a file under the repository), robot enrollment files land with
  their modes, and `mw trace` prints the tree for both id kinds —
  `tools/mw/tests/exec.rs`: `ms66_zenoh_passwords_reach_only_kubectl`,
  `ms66_robot_enrollment_lands_in_the_robot_dir`,
  `ms66_trace_prints_span_trees_from_tempo` *(mw)*.

### Containers and the robot VM (nix, MS40–MS59)

The top-level `flake.nix` builds every service binary listed in
`nix/binaries.nix` as a static, libc-free `*-unknown-linux-none`
executable (`nix/linux-none.nix`: the real std from jvishnefske/rust-std,
rebuilt with `-Zbuild-std` on its pinned nightly, rust-lld, an ordinary
gcc for `ring`'s C code), wraps
each in an OCI image, and builds the emulated robot: a NixOS module
(`nix/robot.nix`) and a QEMU VM on top of it. nixpkgs is nixos-26.05, not
the lab repo's nixos-24.11, because 24.11 has no spiffe-helper and its
SPIRE (1.11) is too far behind the lab's SPIRE server (1.15). Checks named
`checks.<name>` run under `nix flake check`.

- [x] MS40 Every entry of `nix/binaries.nix` (cargo package plus `--example`
  or `--bin`) builds as `packages.<name>`, a `x86_64-unknown-linux-none`
  executable with no ELF interpreter and no shared-library dependencies
  (MS59);
  `hello` (`service/examples/hello.rs`, kind `demo/hello`, `main` is
  `Service::main`) proves the pipeline — `checks.image-hello-contents`
  (readelf on the entrypoint).
- [x] MS41 `packages.image-<name>` is an uncompressed docker-archive tarball
  of image `localhost/mw/<name>:<git short rev, or dev>` holding only the
  binary, CA certificates and zoneinfo: no shell and no `/bin`, `/sbin` or
  `/usr`; it runs as uid/gid 65532 with the binary as entrypoint and
  carries the labels `org.opencontainers.image.source`, `.revision` and
  `.version` — `checks.image-hello-contents`,
  `checks.image-zenohd-contents`.
- [x] MS42 Images are reproducible: layers and config are dated at the epoch
  and the tarball is uncompressed, so a rebuild yields the same bytes —
  `checks.image-hello-contents` (creation date) and
  `nix build --rebuild .#image-hello` (bit-identical rebuild).
- [x] MS43 `packages.image-zenohd` runs zenohd built from the same zenoh
  release as `Cargo.lock`'s `zenoh` crate (1.10.1, wire compatible with
  the services); evaluation fails if the lock moves to another release
  without the pin following — `checks.image-zenohd-contents` and the
  assertion in `nix/linux-none.nix`.
- [x] MS44 The robot module runs spire-agent (join_token attestor, server
  address, token and SPIFFE-format trust bundle read at run time from
  `/var/lib/mw-robot`, so the image holds no secret), spiffe-helper as uid
  1000 writing the SVID, key and bundle to `/run/spiffe`, Envoy (admin
  127.0.0.1:15000, h2c 127.0.0.1:15001, Zenoh TCP 127.0.0.1:17447) and the
  robot app as uid 1000. An unprovisioned robot boots with the app up and
  spire-agent held back by its path condition. Envoy is up too when every
  setting of its own is in `environmentDefaults`; when one is left to
  `robot.env` (`serverFromEnvFile`, JC14) Envoy is held back until that
  file exists. Either way no unit has failed —
  `checks.robot-boots` (subtest "unprovisioned robot boots: the app up,
  envoy and the agent held back, nothing failed"), `checks.robot-pi-boots`
  (subtest "services up without a Pico, nothing failed", with the settings
  built in).
- [x] MS45 Provisioned through `/var/lib/mw-robot` against a SPIRE server in
  the sandbox, the robot attests, receives `spiffe://infra.local/robot/test`
  for selector `unix:uid:1000`, Envoy loads that SVID without a restart
  (file-based SDS, reloaded on rename), and an h2c request on 15001 and a
  TCP stream on 17447 reach a gateway that requires a client certificate
  from the same trust domain, the request with its `:authority` intact —
  `checks.robot-boots`.
- [x] MS46 `nixosConfigurations.robot-vm` builds as a QEMU VM whose launcher
  (`nix run .#robot-vm -- --tap TAP | --bridge BR [--state DIR]`) attaches
  a second NIC with the lab MAC (static address 192.168.66.21/24) and
  shares the state directory as `/var/lib/mw-robot`; it needs no
  privileges itself — `checks.robot-vm`, `checks.robot-vm-launcher`.
- [x] MS47 `mw-service` and its examples pass clippy with `-D warnings`
  (pinned stable rustc, the glibc build: lints do not depend on the
  target) — `checks.clippy`.
- [x] MS48 `nix run .#e2e` builds every image and prints the end-to-end
  plan without touching the lab (Phase 3 fills in the steps) —
  `checks.e2e-plan`.

The Raspberry Pi robot (MS49–MS56) is the same robot module on a
Raspberry Pi Zero 2 W or Pi 3 (both BCM2710, aarch64), which is also the
MCU gateway for one USB-attached board running the RP base firmware and
the host of the Linux payload runner `mw-posix-node`. `nix/robot-pi.nix` is
that role without Pi hardware, `nix/robot-pi-sd.nix` puts it on nixpkgs'
`sd-image-aarch64`, `nix/gateway.nix` and `nix/posix-node.nix` are the two
service modules. `nixosConfigurations.robot-pi` evaluates for an aarch64
build machine, `robot-pi-cross` for an x86_64 one (cross compiled, with
the kernel and Envoy substituted from the native aarch64 cache).

- [x] MS49 Every entry of `nix/binaries.nix` also builds as a static
  `aarch64-unknown-linux-none` executable (rust-std's target JSON):
  `packages.x86_64-linux.<name>-aarch64` cross compiles it (the
  `pkgsCross.aarch64-multiplatform` C compiler for `ring`, rust-lld
  links), `packages.aarch64-linux.<name>` builds it natively; the x86_64
  builds are unchanged (same derivations) — `checks.aarch64-static`
  (MS59's ELF checks for AArch64), `checks.aarch64-startup` (MS57's start
  under qemu-user). Entries whose directory does not exist yet (`mw-posix-node`
  until `posix-node/` lands) are skipped by the flake. *Verified cross
  compiled; the native aarch64 build is exercised by the release job
  (MS55).*
- [x] MS50 The Pi role runs the robot module with Envoy at one worker, Go
  memory limits on spire-agent and spiffe-helper, a `MemoryMax` on every
  service of ours, zstd zram swap of half the RAM and a 48 MiB journal; in
  a 512 MiB VM it boots with Envoy and the robot app up, spire-agent and
  sshd held back by their path conditions and no failed unit. Root has no
  password; sshd reads keys only from `/var/lib/mw-robot/authorized_keys`,
  starts only once that file exists and never takes a password —
  `checks.robot-pi-eval`, `checks.robot-pi-boots` (subtests "services up
  without a Pico", "memory", "sshd with a key file").
- [x] MS51 `mw-gateway` runs as the system user `mw-gateway`, the only
  service user in `dialout`, with `MW_GATEWAY_SERIAL=/dev/mw-pico` fixed
  on its command line (robot.env cannot move it) and systemd hardening
  (no capabilities, `DevicePolicy=closed` plus `char-ttyACM`, strict file
  system protection). `70-mw-pico.rules` gives a ttyACM whose USB device
  is vendor 2e8a, product 000a (RP2040) or 0009 (RP2350), manufacturer
  `middleware`, product `rp-base` (`firmware-rp/src/usb.rs`) the symlink
  `/dev/mw-pico` and `SYSTEMD_WANTS=mw-gateway.service`; the unit is
  bound to that device unit, so with no board it stays inactive (not
  failed), and it restarts with delays growing from 2 s to 1 min and no
  start limit. New `MW_GATEWAY_*` variables go into
  `services.mw-gateway.environment` or robot.env —
  `checks.robot-pi-eval`, `checks.robot-pi-boots` (subtests "gateway
  waits for the board", "udev rule installed and valid"). *The board
  appearing and the gateway starting on it is a hardware step (MS56).*
- [x] MS52 `mw-posix-node` runs as the system user `mw-posix-node` with its own
  state directory, `MW_ZENOH_ROUTER` on the robot Envoy, `MW_PORT` 50053
  (the gateway has 50052), hardening without `MemoryDenyWriteExecute` (a
  wasm runtime may compile code) and no device access unless
  `supplementaryGroups` names a group — `checks.robot-pi-eval`,
  `checks.robot-pi-image` (the unit in the cross image) and
  `checks.robot-pi-boots` (the node starts, reports its node id and state
  directory, and retries the router).
- [x] MS53 `packages.x86_64-linux.sd-image-robot-pi` (cross) and
  `packages.aarch64-linux.sd-image-robot-pi` (native) are one
  `mw-robot-pi.img.zst`, at most 600 MiB compressed and 2.5 GiB unpacked (475 MiB and 2097 MiB
  cross built at the time of writing),
  with the Pi firmware, `config.txt` (a `[pi02]` section),
  `u-boot-rpi3.bin` and the firmware's Zero 2 W and Pi 3 device trees on
  the FAT partition, the kernel's `bcm2837-rpi-zero-2-w.dtb` and
  `bcm2837-rpi-3-b*.dtb` for U-Boot, a unit for every service and the
  udev rule in the system, static AArch64 `mw-gateway` and `mw-robot`,
  and the root file system holding only `boot/` and `nix/` —
  `checks.robot-pi-image` (x86_64, on the cross image). *The native
  image and `checks.aarch64-linux.robot-pi-image` run only in the release
  job (MS55).*
- [x] MS54 No secret or site setting is in the image: no network,
  token, bundle, robot.env, Wi-Fi file, authorized key or SSH host key in
  `/etc` or any store path of the closure. At boot `mw-provision` moves
  `join-token`, `bundle.spiffe`, `robot.env`, `wpa_supplicant.conf` and
  `authorized_keys` from the FAT partition's `mw-robot/` into
  `/var/lib/mw-robot` (0600 root, the bundle 0644) and deletes them there;
  `mw-wifi` runs wpa_supplicant on wlan0 only when `wpa_supplicant.conf`
  exists; eth0 and wlan0 use DHCP unless robot.env sets `MW_NET_ADDRESS`
  (with `MW_NET_INTERFACE`, `MW_NET_GATEWAY`, `MW_NET_DNS`), which
  `mw-net-config` writes as a networkd file before networkd starts, a
  malformed value leaving DHCP in place — `checks.robot-pi-eval`,
  `checks.robot-pi-image`, `checks.robot-pi-boots` (subtests "provision
  from the boot partition", "static address from robot.env").
- [ ] MS55 `.github/workflows/release-robot-pi.yml`, apart from the
  esp-base release: on a tag `robot-pi-v<version>` its `sd-image` job
  (ubuntu-24.04-arm, `cachix/install-nix-action@v31`) builds the native
  image and its check, and `release` attaches `mw-robot-pi-<tag>.img.zst`
  and its `.sha256` to that tag's release (created if missing); a manual
  run keeps both as an artifact and publishes nothing. Untrusted values
  reach `run:` only through `env`. *Open until a tag or manual run shows
  the job working.*
- [ ] MS56 On a Raspberry Pi Zero 2 W: the image boots from the card,
  joins Wi-Fi from a dropped `wpa_supplicant.conf`, and plugging in a
  Pico with the RP base firmware creates `/dev/mw-pico` and starts
  `mw-gateway`. *Hardware procedure; not yet run.*
- [x] MS57 The static service binaries get past their Zenoh
  configuration at start: on the main thread of a static musl binary
  `stacker` cannot measure the stack and the configuration parse failed
  with "stack limit reached", so `mw-gateway` and `mw-posix-node` drive their
  runtime on one spawned thread with an 8 MiB stack
  (`mw_service::block_on_thread`, `MAIN_STACK_BYTES`) —
  `stack::tests::ms57_the_future_runs_on_a_spawned_thread_and_returns_its_output`,
  `ms57_the_zenoh_configuration_parses_on_that_thread`,
  `ms57_a_panic_on_the_thread_reaches_the_caller` *(mw-service)*;
  `checks.static-startup` (the x86_64 static `mw-gateway` and `mw-posix-node`
  started against a loopback router report no configuration error and get
  further: the gateway to its serial port, the node still running at the
  timeout; a binary that cannot start at all fails the check),
  `checks.aarch64-startup` (the same for the aarch64 build, under
  qemu-user).
- [x] MS58 The Pi image does not wait for `network-online.target`
  (`systemd.network.wait-online.enable = false`): an unprovisioned Pi
  never comes online, and the wait failed a unit on every boot; Envoy
  retries its upstream connections itself — `checks.robot-pi-eval`,
  `checks.robot-pi-boots` (subtest "services up without a Pico, nothing
  failed").
- [x] MS59 The service binaries and zenohd link no libc, musl's included:
  each is built for `x86_64-unknown-linux-none` (or
  `aarch64-unknown-linux-none`, MS49) against jvishnefske/rust-std (flake
  input `rust-std`, sources only), whose patched std talks to the kernel
  through its runtime crate `linux_none_rt` (entry point, TLS, threads,
  allocator, vDSO clock and the libc functions crates call). Every one is
  a static, non-PIE ET_EXEC for its machine with no program interpreter,
  no dynamic section and no undefined symbol but weak ones — `checks.x86_64-static`,
  `checks.aarch64-static` (`nix/tests/linux-none-elf.nix`: readelf and nm).
  `mw-posix-node-gnu` (dynamic glibc, for `dlopen` of a PKCS#11 module)
  is the one exception.

### Robots and MCU gateway (RG…)

Two binaries bring devices outside the cluster into the same identity and
pub/sub fabric. `mw-robot` (crate `robot/`) is the Linux robot
application: it runs off cluster behind the robot's local Envoy, which
holds mTLS with the robot's SVID (`spiffe://infra.local/robot/<name>`,
issued through spire-agent's join token attestor) to the cluster's
ingress gateway, so the application itself speaks plaintext to loopback:
h2c to `127.0.0.1:15001` for calls and TCP to `127.0.0.1:17447` for its
Zenoh session to zenohd. `mw-gateway` (crate `gateway/`) bridges one
serial-attached middleware device (the ESP base firmware) to Zenoh: the
device's `app/**` publications, its `disc/<kind>` beacons (re-announced
as `ZenohDiscovery` services bound to the device's MAC, under the
firmware's E21 rules), allowlisted `sys/*` requests through the served
kind `gw/sys`, and signed updates (payloads, RP2350 firmware) from the
updaters it allowlists, under the device's own over-the-air rules
(RG20–RG27). Both are built on `mw-service`; both keep their decisions
in pure cores (`robot::telemetry`, `gateway::bridge`) behind thin shells.
The gateway's key mapping: without `MW_GATEWAY_NAMESPACE` device and
cluster keys are identical (the ESP32-CAM's `app/cam/jpeg` stays
`app/cam/jpeg`); with namespace `<ns>` the device's `app/<rest>` is the
cluster's `app/<ns>/<rest>`. Tests marked *(mw-robot)* or *(mw-gateway)*
run under `cargo test -p <crate>` and `cargo test --workspace`; none opens
a serial port, and network tests use 127.0.0.1 only.

- [x] RG1 The robot's state counts ticks, answered and failed calls and
  the last round trip; its telemetry on `app/robot/<name>/state` is one
  JSON object naming the tick's trace (`traceparent` form) —
  `telemetry::tests::rg1_state_counts_ticks_and_outcomes`,
  `rg1_telemetry_is_one_json_object_with_the_trace` *(mw-robot)*.
- [x] RG2 `RobotConfig::from_env` requires `MW_ROBOT_NAME` (an RFC 1123
  label) and parses `MW_ROBOT_PERIOD_MS` (10 ms to 1 h, default 1 s) and
  `MW_ROBOT_CALL` (a `Service/Method` kind, default `demo/echo`); the
  service is `robot/<name>`, calling that kind and publishing
  `app/robot/<name>/**` —
  `config::tests::rg2_robot_config_parses_and_requires_a_name`
  *(mw-robot)*.
- [x] RG3 Off cluster the runner configuration defaults to the local
  Envoy: `MW_ZENOH_ROUTER` `tcp/127.0.0.1:17447`, and a called kind that
  neither `MW_STATIC_ENDPOINTS` nor `MW_SERVICE_MAP` maps gets
  `<kind>=127.0.0.1:15001@<kind with - for />.apps.svc.cluster.local:50051`;
  configured values win —
  `config::tests::rg3_runner_defaults_point_at_the_local_envoy`
  *(mw-robot)*.
- [x] RG4 Each tick the robot starts a sampled root span with request id
  `<name>-<seq>`, calls the kind through `Ctx::client` over its static
  endpoint with a deadline of one period, and publishes its state through
  `Ctx::publisher`; in process (the "Envoy" a direct loopback hop to a
  gRPC echo service, a Zenoh session on loopback for the router) the echo
  handler sees the robot's span as `traceparent` and its request id, the
  published state names the same trace, and a robot whose called kind has
  no static endpoint fails at start with `ServiceError::Unmapped` —
  `robot/tests/robot.rs`:
  `rg4_robot_calls_through_its_envoy_with_trace_and_publishes_state`,
  `rg4_robot_without_a_static_endpoint_fails_at_start` *(mw-robot)*.
- [x] RG5 `mw-service` gains static endpoints (an additive API change):
  `MW_STATIC_ENDPOINTS=<kind>=[http://]<dial host:port>@<authority host:port>,...`
  parses into `Config::static_endpoints` (`endpoints::StaticEndpoints`;
  malformed entries and repeated kinds are `ConfigError::StaticEndpoint`
  naming the entry); `StaticEndpoint::client` is a `MeshClient` dialing
  through the address with the authority as `:authority` and a
  one-record, never-expiring directory; `Config::static_endpoint` looks a
  kind up and `unmapped_calls` counts statically mapped kinds as mapped —
  `endpoints::tests::rg5_static_endpoints_parse_dial_and_authority`,
  `rg5_static_endpoint_errors_name_the_entry`,
  `rg5_static_client_routes_the_kind_to_the_authority`,
  `config::tests::rg5_static_endpoints_map_calls_off_cluster`
  *(mw-service)*. *The runner's own use of it (MS8) is phase 2A's.*
- [x] RG6 `KeyMap` maps `app` and the keys below it between device and
  cluster, identically or under one namespace segment, segment-wise (so
  `app/benchmark` is not under `app/bench`), refusing keys that would
  exceed the key length — `bridge::tests::rg6_key_map_identity_and_namespace`
  *(mw-gateway)*.
- [x] RG7 A device's `app/**` publication is relayed on the mapped key
  with its payload unchanged; `sys/log` is kept in the log tail and never
  published; any other key (`sys/payload/status`, ...) stays on the
  device — `bridge::tests::rg7_app_publications_map_and_others_stay`
  *(mw-gateway)*.
- [x] RG8 A beacon from the bound device is announced with node = the
  device (filled in when the beacon names none); a refresh announces
  nothing, a changed record is re-announced, a goodbye withdraws, a
  goodbye for an unknown record does nothing —
  `bridge::tests::rg8_beacons_announce_with_the_device_node` *(mw-gateway)*.
- [x] RG9 E21 on the serial link: the gateway learns the device's node id
  from its `sys/info` reply (retried every 2 s, rechecked every 30 s) and
  refuses every beacon until then; a device without a node id never
  binds; with `MW_GATEWAY_DEVICE_MAC` only that device binds; a beacon
  declaring another node is refused; the device holds at most 4 records
  and a new one beyond is refused, never evicting; a different device on
  the port withdraws the previous one's records. Refusals are counted —
  `bridge::tests::rg9_beacons_are_bound_to_the_device`,
  `rg9_device_cap_and_rebinding` *(mw-gateway)*.
- [x] RG10 Records whose TTL runs out are withdrawn —
  `bridge::tests::rg10_expiry_withdraws` *(mw-gateway)*.
- [x] RG11 Cluster samples reach the device only on the configured
  downlink filters (at most 8, under the cluster prefix), mapped back to
  the device's keys — `bridge::tests::rg11_downlink_only_for_declared_filters`;
  `gateway/tests/gateway.rs`:
  `rg11_cluster_samples_reach_the_device_on_declared_filters_only`
  *(mw-gateway)*.
- [x] RG12 `gw/sys` takes `[key_len][key][body]`. Update keys
  (`sys/loader/*`, `sys/payload/start|stop|status`, `sys/trust/info`,
  `sys/fw/*`) are decided by the update gate (RG20) and never by the
  plain allowlist; `sys/trust/claim` is always `Denied`. Of every other
  key only exact allowlisted `sys/...` keys pass (default `sys/info`,
  forwarded to the device, and `sys/log`, answered from the log tail),
  and listing an update or trust key in `MW_GATEWAY_SYS_ALLOW` does not
  open it; the rest is `Denied` and counted. Without updaters every
  update request is `Denied` too —
  `bridge::tests::rg12_sys_allowlist`, `rg12_sys_request_body_round_trips`
  *(mw-gateway)*.
- [x] RG13 Bounds: the log tail keeps the newest 2 KiB; at most 4 device
  requests are outstanding, each failing with `DeadlineExceeded` at its
  deadline; the shell's queues (uplink 32, discovery 16, commands 16) drop
  the newest item when full and count it, never displacing a queued one;
  a handler with no gateway answers `Unavailable` —
  `bridge::tests::rg13_log_tail_keeps_the_newest_bytes`,
  `rg13_pending_is_bounded_and_expires`,
  `shell::tests::rg13_full_queues_drop_the_newest_and_count`,
  `rg13_detached_sys_forward_is_unavailable` *(mw-gateway)*.
- [x] RG14 `io::ChannelIo` is an `embedded-io-async` byte stream over two
  bounded channels (the serial port's two threads in the binary, an
  in-memory cable in tests) that keeps the unread part of a chunk and
  reports a closed peer — `io::tests::rg14_pair_carries_bytes_both_ways_and_keeps_partial_chunks`
  *(mw-gateway)*.
- [x] RG15 `GatewayConfig::from_env` parses `MW_GATEWAY_SERIAL` (default
  `/dev/ttyUSB0`), `MW_GATEWAY_BAUD` (115200), `MW_GATEWAY_NAMESPACE`,
  `MW_GATEWAY_DOWNLINK`, `MW_GATEWAY_SYS_ALLOW`, `MW_GATEWAY_DEVICE_MAC`,
  `MW_GATEWAY_SYS_TIMEOUT_MS` (2000) and `MW_GATEWAY_ALLOW_CALLERS`; a
  malformed value names its variable —
  `config::tests::rg15_defaults`, `rg15_parses_every_variable`,
  `rg15_malformed_values_name_the_variable` *(mw-gateway)*.
- [x] RG16 End to end over an in-memory serial cable and Zenoh on
  loopback: a fake device's `disc/cam/jpeg` beacon shows up in a cluster
  session's `ZenohDiscovery` browse as `Up` with node = the device's MAC,
  and its goodbye as `Down`; a beacon naming another node is never
  announced while the device's own beacons are —
  `gateway/tests/gateway.rs`:
  `rg16_device_beacon_is_announced_on_zenoh_with_the_device_node`,
  `rg16_spoofed_beacon_is_refused` *(mw-gateway)*. On hardware: the RP
  base firmware announces itself and its served keys on the serial link
  (V21–V24; the run behind the gateway is V25, open); the ESP32-CAM's
  firmware still sends its beacon on ESP-NOW only, so its hardware run
  needs the beacon on the serial port too (README, "MCU gateway").
- [x] RG17 A camera frame cut into `middleware::stream` chunks (166 data
  bytes, as the camera route) crosses the gateway byte for byte and in
  order on `app/cam/jpeg`, and reassembles to the frame —
  `gateway/tests/gateway.rs`: `rg17_camera_chunks_cross_the_gateway_intact`
  *(mw-gateway)*.
- [x] RG18 Through the served kind `gw/sys` (the `mw-service`
  `ServiceHandler` the runner calls) of a gateway with no updaters (the
  default): `sys/info` reaches the device and returns its `DeviceInfo`;
  `sys/loader/begin`, `chunk`, `commit`, `sys/trust/claim` and
  `sys/payload/start` are `Denied` and never reach the device; `sys/log`
  returns the device's log lines. With updaters configured, RG25 and
  RG26 cover what reaches the device and for whom —
  `gateway/tests/gateway.rs`:
  `rg18_sys_info_is_forwarded_and_the_loader_is_refused` *(mw-gateway)*.
- [x] RG19 Both crates are host only: no embedded feature set depends on
  them, `mw-robot` enables no embedded feature of `middleware`, and
  `mw-gateway` enables only `serial` (the link codec) beside its host
  features (`zenoh`; `grpc` and `istio` for `serve_sys`, RG22) and
  `trust` (the update gate verifies control signatures with the device's
  own `loader::trust::verify_signature`, Ed25519 and P-256 alike, RG20;
  `trust` is no_std crypto and pulls in nothing of the host set) —
  `scripts/check-features.sh` (block "RG19", and both crates in
  `CLOUD_CRATES` for every F1 set).

**Updates through the gateway (RG20–RG27).** Over its serial port the
device grants physical-access authority (a serial `begin` stops the
payload, `start`/`stop` are unsigned, an unclaimed device accepts any
commit), and every `gw/sys` request reaches it that way. So the gateway's
pure update gate (`gateway::update`) applies the device's over-the-air
policy (`esp_base::ota::admit`, O-section) to mesh callers, with the
caller's SPIFFE ID (`RequestMeta::principal`, from the sidecar's
`x-forwarded-client-cert`) in place of the radio peer's MAC, and only for
principals in `MW_GATEWAY_UPDATERS` (empty by default: updates
disabled). The device still verifies every signed commit; the gateway
only refuses more. Unsigned `start`/`stop` are refused for updaters as
well: the gateway requires and verifies the signed control request the
device requires over the air, then forwards the serial form (empty
body).

| `gw/sys` key | not an updater | updater, device not known claimed | updater, claimed device |
|--------------|----------------|-----------------------------------|-------------------------|
| `sys/trust/info`, `sys/fw/info`, `sys/payload/status` | `Denied` | forwarded (read only) | forwarded (read only) |
| `sys/loader/begin`, `sys/fw/begin` | `Denied` | `Denied` | starts a transfer owned by the caller; another caller's live transfer: `InvalidRequest`, that transfer untouched |
| `sys/loader/chunk`, `sys/fw/chunk` | `Denied` | `Denied` | the owner of a transfer of that kind only, else `InvalidRequest` |
| `sys/loader/commit`, `sys/fw/commit` | `Denied` | `Denied` | owner first (else `InvalidRequest`, untouched); then signed only (`[version][signature]`, or the 64-byte firmware signature): unsigned is `Denied` and ends the owner's transfer; forwarded, the device checks the signature; the transfer ends with the answer |
| `sys/fw/reboot`, `confirm`, `abort` | `Denied` | `Denied` | forwarded unless another caller's transfer is live (`InvalidRequest`) |
| `sys/payload/start`, `stop` | `Denied` | `Denied` | a signed control request only, verified by the gateway with the device's own check for the pinned key's kind (Ed25519 or ECDSA P-256, `loader::trust::verify_signature`; pinned key from `sys/trust/info`, target = the first six bytes of the device's node id, the op, counter strictly above the last accepted, persisted before forwarding, RG27); forwarded with an empty body; else `Denied`; no known floor: `Unavailable` |
| `sys/trust/claim`, unknown `sys/fw/*`, `sys/trust/*` | `Denied` | `Denied` | `Denied` |

"Claimed" is the device's last `sys/trust/info` answer: the gateway asks
after binding and on every recheck, and forwarded answers update it; a
different device on the port forgets it and the transfer. A transfer
left idle for 60 s is abandoned (the next `begin` takes over). Every
mutating request needs an `x-request-id`; a resend with the same id from
the same principal is answered from a bounded replay cache (8 entries,
120 s): `Unavailable` while the first copy is at the device, its answer
afterwards, `InvalidRequest` if the id names another request, and the
device's answer is kept even when it arrives after the caller's
deadline. A device body that would not fit one serial frame is refused
before it is sent. The gateway waits `MW_GATEWAY_UPDATE_TIMEOUT_MS`
(default 20 s) for an update answer; the caller waits at most that and
its own deadline. The client is `mw-update` (`gateway::remote`), which
runs `mwctl`'s own `upload` and `fw_update` over a `gw/sys` endpoint.

- [x] RG20 The update gate decides every row of the table above: only
  updaters pass, a disabled gate denies all; read-only keys need no claim;
  mutations need a claimed device; one transfer at a time, owned by its
  caller, others' begin/chunk/commit/reboot/confirm/abort refused without
  disturbing it, an idle transfer taken over after 60 s; commits signed
  only (an unsigned one ends the owner's transfer); start/stop only with a
  verified signed control request (wrong op, device, key or an old
  counter refused, the counter used up, forwarded with an empty body),
  verified with the device's own check for the pinned key's kind, so a
  P-256-claimed device's signed start passes and a forged one (another
  P-256 key, an Ed25519 key, a flipped bit) is refused exactly where the
  device's `accept_control` refuses it; a new device forgets trust and
  transfer; `sys/trust/claim` never passes —
  `update::tests::rg20_keys_classify_and_claim_never_passes`,
  `rg20_only_updaters_pass_and_disabled_denies_all`,
  `rg20_read_only_requests_need_no_claim`,
  `rg20_one_transfer_owned_by_its_caller`,
  `rg20_an_idle_transfer_is_taken_over`, `rg20_commits_must_be_signed`,
  `rg20_start_and_stop_need_a_verified_signed_control`,
  `rg20_a_p256_pinned_key_is_verified_as_the_device_does`,
  `rg20_another_device_forgets_trust_and_transfer`; end to end through
  `gw/sys` to a fake device claimed with a P-256 key, `gateway/tests/updates.rs`:
  `rg20_a_p256_claimed_devices_signed_start_passes_and_a_forged_one_is_refused`
  *(mw-gateway)*.
- [x] RG21 Resends act once: mutating requests need an `x-request-id`; a
  repeat while in flight is `Unavailable`, an answered one is replayed
  (refusals included), the same id for another request is
  `InvalidRequest`, another principal's identical id is a different
  request, an unanswered request is forgotten so its resend goes out
  again; the cache is bounded (oldest answered entry dropped, in-flight
  entries never displaced, large answers not kept) and ages out; a body
  over one serial frame is refused and a full 512-byte chunk fits; the
  handler waits the update timeout for update keys, cut to the caller's
  deadline; the client resends with the same id on `DeadlineExceeded`,
  `Unavailable` or a transport failure, at most `--attempts` times, and
  stops at any other answer —
  `update::tests::rg21_resends_are_answered_once_and_oversized_bodies_refused`,
  `update::replay::tests::rg21_a_request_runs_once_and_repeats_replay_its_answer`,
  `rg21_the_cache_is_bounded_and_expires`,
  `shell::tests::rg21_the_wait_follows_the_key_and_the_callers_deadline`,
  `remote::tests::rg21_resends_carry_the_same_request_id`,
  `rg21_final_answers_and_exhausted_attempts` *(mw-gateway)*.
- [x] RG22 The gateway's `serve_sys` answers `gw/sys` calls taken with
  `middleware::grpc::GrpcResponder::next_call` (MS20): each owned
  `PendingCall` gives the key, body and `RequestMeta` with the deadline
  measured when read, and is answered with its result or the error's gRPC
  status; any key but `gw/sys` is `NotFound` —
  `grpc::responder::tests::ms6_next_call_hands_over_an_owned_call_answered_later`;
  `serve_sys` through RG25 and RG26.
- [x] RG23 `GatewayConfig::from_env` parses `MW_GATEWAY_UPDATERS` (up to
  8 SPIFFE IDs, default none), `MW_GATEWAY_UPDATE_TIMEOUT_MS`
  (1..=120000, default 20000) and `MW_GATEWAY_STATE` (an absolute
  directory, default `/var/lib/mw-gateway`); updaters are admitted to
  `gw/sys` beside `MW_GATEWAY_ALLOW_CALLERS`; `bridge_with_floor` sets
  the control counter floor and `bridge()` has none (fail closed);
  malformed values name the variable —
  `config::tests::rg23_updaters_and_update_timeout_parse`,
  `rg15_defaults` *(mw-gateway)*.
- [x] RG24 `mw-update`'s command line (`info`, `upload --key [--version]
  [--start [--counter]]`, `start|stop --key [--counter]`, `fw info|update
  --key [--version] [--no-reboot]|reboot|confirm|abort`, `--endpoint` or
  `MW_STATIC_ENDPOINTS`'s `gw/sys` entry, `--timeout`, `--attempts`)
  parses purely, requires a key for every signed request (`--key
  <KEYFILE>`, an Ed25519 key file, or `--pkcs11 <LABEL>`, a token key such
  as the TPM's P-256 `mw-release`; one of them) and refuses misplaced
  options; jobs load their files through an injected reader, open a token
  key through an injected opener, and default the version and counter to
  the clock —
  `remote::cli::tests::rg24_command_line_parses_each_command`,
  `rg24_command_line_errors`, `remote::tests::rg24_jobs_load_their_inputs`
  *(mw-gateway)*.
- [x] RG25 End to end (in-memory cable, a claimed fake device running the
  real loader and trust check, `gw/sys` over gRPC on 127.0.0.1 behind
  stand-in sidecars setting `x-forwarded-client-cert`, `mw-update`'s
  `MeshSysCall` through a static endpoint): a caller not in
  `MW_GATEWAY_UPDATERS` is `Denied` and no loader or payload request
  reaches the device; the updater's signed upload installs (begin, three
  chunks, the 68-byte signed commit) and its signed start reaches the
  device with an empty body; an unsigned (wrongly signed) start is
  `Denied`; a replayed version is refused by the device; a resend with
  the same request id runs once, a reused id is refused, and a device
  answer arriving after the caller's deadline is replayed to the resend
  instead of the request running again — `gateway/tests/updates.rs`:
  `rg25_an_updater_uploads_a_signed_payload_and_others_are_denied`,
  `rg25_a_resend_with_the_same_request_id_runs_once`,
  `rg25_a_late_answer_after_the_callers_deadline_is_replayed_not_rerun`
  *(mw-gateway)*.
- [x] RG26 End to end as RG25 with the fake device a Pico 2 running the
  real `FwService` on the in-memory RP2350 bootrom model: a non-updater's
  `fw update` is `Denied`; the updater's goes through `sys/fw/info`,
  `begin`, every 512-byte chunk, the signed `commit`, `reboot` and
  `confirm`, and `sys/fw/info` then reports Confirmed —
  `gateway/tests/updates.rs`:
  `rg26_an_rp2350_firmware_update_reaches_the_device_and_is_confirmed`
  *(mw-gateway)*. Open: the `mw-gateway` binary serves `gw/sys` only once
  the runner does (MS6); after a real Pico 2 reboots, its USB device
  re-enumerates and the gateway exits for its supervisor to restart (not
  run on hardware).
- [x] RG27 The signed start/stop counter floor survives restarts on a
  host without a real-time clock and fails closed. Every accepted
  counter is written to `<MW_GATEWAY_STATE>/control-counter` (temporary
  file, fsync, rename, directory fsync; never lowered) before the request
  is forwarded; a failed write (or no store at all) refuses the request
  `Unavailable`, rolls the counter back, counts it and forwards nothing.
  At start the floor is the larger of the persisted counter and the
  clock, the clock counting only from 2026-01-01T00:00:00Z on; with no
  state and an unsynced or unreadable clock, or an unreadable state
  file, there is no floor and every signed start/stop is `Unavailable`,
  never a floor of 0. Uploads stay available without a floor: the device
  checks and persists a signed commit's version itself. One floor serves
  the port, not one per device: a counter accepted for one device only
  raises the bar for the next, and the signed MAC keeps a captured
  request from working on another device. The floor does not depend on
  the pinned key's kind: a P-256 signed start is persisted before it is
  forwarded like an Ed25519 one —
  `state::tests::rg27_the_floor_is_the_persisted_counter_or_a_sane_clock`,
  `rg27_a_saved_counter_survives_a_restart_and_beats_a_backwards_clock`,
  `rg27_a_write_failure_is_an_error`,
  `update::tests::rg27_without_a_floor_start_and_stop_fail_closed_and_uploads_stay`,
  `rg27_an_unpersisted_counter_is_rolled_back_and_nothing_forwarded`;
  `gateway/tests/updates.rs`:
  `rg27_a_start_whose_counter_cannot_be_persisted_is_refused_not_forwarded`,
  `rg27_an_accepted_start_is_persisted_before_it_reaches_the_device`,
  `rg20_a_p256_claimed_devices_signed_start_passes_and_a_forged_one_is_refused`
  (its persisted counter) *(mw-gateway)*.

### Key-value persistence (KV…)

The `kv` module: a key-value store behind the async `KvStore` trait and the
blocking `KvStoreSync`, with `Blocking` adapting one to the other.
`tests/kv_conformance.rs` holds the contract cases; `tests/kv.rs` runs them
as `table::*` (`Blocking<KvTable>`), `remote::*` and `remote_small_pages::*`
(`RemoteKv` over the memory bus to a `KvHandler`), and `tests/kv_file.rs`
*(kv-file)* runs them as `file_sync::*` and `file_batched::*`. A case named
below without a prefix runs under every one of those modules that applies.

- [x] KV1 Every write is stamped with a revision from one counter per store:
  from 1, strictly increasing, consecutive while the store stays open, and
  never reused. A delete returns the removed entry's revision and consumes
  a new one —
  `revisions_start_at_one_and_increase`,
  `kv::table::tests::put_overwrite_keeps_one_entry_and_restamps`,
  `kv::table::tests::exhausted_revisions_fail_without_writing`.
- [x] KV2 `Expect::{Any, Absent, Exact}` makes a put or delete
  compare-and-swap; a mismatch is `Conflict` carrying the current revision
  (`None` if absent) —
  `expect_semantics_and_conflict_revision`,
  `kv::tests::expect_holds_truth_table`.
- [x] KV3 No error changes the store or consumes a revision. Deleting an
  absent key under `Any` or `Absent` returns `Ok(None)` and writes nothing —
  `errors_leave_the_store_unchanged`, `delete_of_absent_key_writes_nothing`,
  `kv::table::tests::delete_semantics`.
- [x] KV4 Reads copy into the caller's buffer; a value that does not fit is
  `BufferTooSmall { needed }` and the entry is intact. A key or value over
  `LIMITS` is `TooLarge`; a store with no room for a new key is `Full` —
  `buffer_too_small_reports_needed_size`,
  `scan_buffer_too_small_reports_needed_size`, `too_large_is_refused`,
  `full_at_capacity`,
  `kv::table::tests::full_rejects_new_keys_but_not_updates`,
  `kv::table::tests::limits_follow_the_const_parameters`.
- [x] KV5 Scans visit matching entries in key byte order, strictly after
  the `after` cursor, stop on `Flow::Stop`, and resuming from the last key
  seen visits every entry exactly once —
  `scan_visits_keys_in_byte_order`, `scan_prefix_filter_is_segment_wise`,
  `scan_after_is_exclusive`, `scan_stops_on_flow_stop`,
  `scan_paging_visits_every_entry_once`.
- [x] KV6 `KvTable` is heap-free and builds for `thumbv6m-none-eabi`; with
  no features the crate stays `no_std` —
  `scripts/check-features.sh`, `cargo build --no-default-features`,
  `kv::table::tests::entries_stay_sorted_by_key_bytes`.
- [x] KV7 The `kv::wire` format round-trips every request and response,
  matches its documented layout, and rejects truncated, garbled,
  out-of-order or trailing input with an error, never a panic —
  `kv::wire::tests::requests_round_trip`, `responses_round_trip`,
  `layout_is_as_documented`, `sizes_cover_the_worst_case`,
  `every_truncation_of_a_valid_message_is_an_error`,
  `garbled_input_never_panics_and_valid_decodes_reencode`,
  `pages_out_of_order_or_with_trailing_bytes_are_rejected`.
- [x] KV8 `RemoteKv` over any `Requester` and `KvHandler` over any
  `Responder` pass the whole contract, including multi-page scans. Store
  errors arrive unchanged; transport, malformed and unexpected replies are
  `Backend` —
  `tests/kv.rs`: `remote::*`, `remote_small_pages::*`,
  `remote_transport_error_is_backend`;
  `kv::remote::tests::store_errors_are_preserved`,
  `backend_codes_and_transport_errors_map_to_backend`,
  `malformed_and_unexpected_replies_are_errors`,
  `scans_page_through_small_replies`.
- [x] KV9 *(kv-file)* `FileKv` persists across reopen and keeps its revision
  counter across reopen and compaction, even after deleting the
  highest-revision key. In `Batched` mode, revisions of lost writes are never
  reissued —
  `tests/kv_file.rs`: `file_sync::revisions_survive_reopen`;
  `kv::file::tests::entries_persist_across_reopen`,
  `revision_counter_survives_compaction_after_deleting_the_highest_key`,
  `compaction_shrinks_the_log_and_preserves_entries_and_revisions`,
  `batched_mode_reserves_revisions_so_lost_writes_are_not_reissued`,
  `batched_mode_flushes_and_persists`.
- [x] KV10 *(kv-file)* A torn final record (any truncation) is dropped on
  open and the prior state returns; damage before an intact record is
  `Corrupt { offset }` and leaves the file untouched —
  `kv::file::tests::every_truncation_of_the_last_record_reopens_to_the_prior_state`,
  `crc_corruption_in_the_middle_is_an_error`;
  `kv::file::log::tests::every_truncation_of_the_last_frame_is_a_torn_tail`,
  `damage_before_an_intact_frame_is_corruption`.
- [ ] KV11 *(kv-file)* A failed append or sync rolls back or poisons the
  store as documented. Not yet tested: needs fault injection.

### SMBus multi-master transport (SB…)

`smbus` (feature `smbus`, `no_std`, no heap): the middleware over one I2C
bus shared by several microcontrollers, using SMBus conventions. Every node
is a master when it sends (an `embedded-hal-async` 1.0 `I2c`) and a target
at its own 7-bit address when it receives (the crate's own `I2cTarget`
trait, since `embedded-hal` 1.0 has none, implemented by a HAL adapter);
a `Clock` (milliseconds now, microsecond waits) times retries, timeouts and
reassembly. Unicast (requests, replies, errors, `Target::Node`) is an SMBus
Block Write to the destination; publications are Block Writes to a shared
broadcast address, the I2C general call `0x00` by default. Messages larger
than a block stream across up to 128 blocks. The pure core is
`smbus::{address, wire, reassembly, retry}`; `smbus::node::SmbusNode` is the
shell. Tests marked *(smbus)* run under `--features smbus` or
`--all-features`.

- [x] SB1 Addresses are validated 7-bit values: a node address refuses the
  I2C reserved ranges (UM10204 §3.1.12: `0x00..=0x07`, `0x78..=0x7F`) and
  the SMBus reserved addresses (SMBus 2.0 appendix C: `0x08` host, `0x0C`
  alert response, `0x28` and `0x37` ACCESS.bus, `0x61` ARP default), 107
  addresses remain; the broadcast address is the general call or any node
  address; a node's `SenderId` is `SMB` followed by its address and maps
  back to it, and foreign ids map to nothing —
  `smbus::address::tests::sb1_reserved_ranges_are_refused`,
  `sb1_every_other_seven_bit_address_is_a_node`,
  `sb1_broadcast_accepts_general_call_and_node_addresses`,
  `sb1_sender_ids_round_trip_and_reject_foreign_ids`; `tests/smbus.rs`:
  `sb1_reserved_addresses_build_no_node` *(smbus)*.
- [x] SB2 Each fragment is one SMBus Block Write with PEC: command `0xC0`
  plus the kind (publish 1, request 2, reply 3, error 4), count, then data
  holding the sender's address, the message id, the fragment index with a
  last flag, and the fragment's body; the block size `B` is a const generic
  from 4 to 255 (32 by default, SMBus 2.0). Decoding checks length and
  count, then the PEC, then the command and the sender, and never panics:
  every single-bit corruption is rejected, the PEC binds the destination
  address, foreign commands and reserved senders are refused, and 20 000
  pseudo-random inputs pass through both decoders —
  `smbus::wire::tests::sb2_block_layout_is_smbus_block_write_with_pec`,
  `sb2_blocks_round_trip_for_every_kind_and_size`,
  `sb2_bad_blocks_are_rejected`,
  `sb2_foreign_commands_and_bad_sources_are_rejected_after_the_pec`,
  `sb2_encode_refuses_what_does_not_fit`, `sb2_hostile_input_never_panics`
  *(smbus)*.
- [x] SB3 The SMBus Packet Error Code is CRC-8/SMBUS (polynomial `0x07`,
  init 0, no reflection) in `crc`, computed incrementally over the address
  byte with R/W̄, the command, the count and the data: catalogue check
  value `0xF4`, single-byte and Block Write vectors cross-checked with an
  independent implementation, and a transaction followed by its PEC
  checksums to zero — `crc::tests::reference_check_values`,
  `crc::tests::sb3_crc8_smbus_vectors`.
- [x] SB4 Message bodies: a publish is key length, key, payload; a request
  carries the caller's deadline (32-bit milliseconds, all ones for none)
  before its key; a reply is the response; an error is one
  `HandlerError::code`. Bodies are cut into fragments straight from the
  caller's key and payload (no copy of the whole message); a body needs at
  most 128 fragments (3 712 bytes at `B` = 32) and every node also bounds it
  by its `M` (512 by default); malformed bodies are rejected —
  `smbus::wire::tests::sb4_message_bodies_round_trip_through_fragments`,
  `sb4_fragment_counts_are_bounded`, `sb4_malformed_bodies_are_rejected`
  *(smbus)*.
- [x] SB5 Reassembly keeps up to `R` messages in `M`-byte slots keyed by
  sender, kind and message id, so interleaved fragments of several masters
  (and of several messages of one) reassemble independently; in-order
  fragments are appended, index 0 restarts, a repeated fragment is ignored,
  a skipped one abandons the message, a message over `M` is discarded, a
  fragment with no message in progress is an orphan, a partial message
  older than the reassembly timeout on the caller's clock is expired, and a
  full table evicts the oldest; every discard is counted and nothing
  partial is ever returned —
  `smbus::reassembly::tests::sb5_in_order_fragments_complete_and_free_the_slot`,
  `sb5_interleaved_masters_reassemble_independently`,
  `sb5_duplicates_are_ignored_and_gaps_abandon_the_message`,
  `sb5_index_zero_restarts_a_partial_message`,
  `sb5_oversized_messages_are_discarded`,
  `sb5_partial_messages_expire_on_the_callers_clock`,
  `sb5_a_full_table_evicts_the_oldest_message`,
  `sb5_hostile_fragment_streams_never_panic_or_return_partials` *(smbus)*.
- [x] SB6 Failed blocks are retried per block under a bounded policy: lost
  arbitration up to 8 times, NACKs up to 3 times (counted apart, so a block
  is written at most 10 times), a broadcast whose address nobody
  acknowledges is dropped at once as unheard, bus errors propagate at once.
  The backoff after the k-th failure is a whole number of slots from a
  window that doubles per failure (up to 32 slots of 1 ms) chosen by an
  integer hash of the node's address, plus a sub-slot offset unique to the
  address, so two colliding masters never wait the same time; no RNG, no
  floating point; the worst case is under 250 ms per block —
  `smbus::retry::tests::sb6_backoff_stays_within_its_window`,
  `sb6_backoff_is_deterministic_and_differs_between_addresses`,
  `sb6_arbitration_loss_is_retried_a_bounded_number_of_times`,
  `sb6_nacks_and_bus_errors`, `sb6_hal_error_kinds_map_to_faults` *(smbus)*.
- [x] SB7 A node's configuration refuses a broadcast address equal to its
  own and a default peer equal to its own or the broadcast address.
  `Target::Node` must name an SMBus node other than itself (anything else is
  `UnsupportedTarget`); `Target::Any` goes to the configured default peer
  and is `NoTarget` without one (the bus has no service routing) —
  `smbus::node::tests::sb7_config_refuses_self_addressing`,
  `sb7_targets_resolve_to_node_addresses_only` *(smbus)*.
- [x] SB8 Completed publications and requests go to an inbox of `Q` entries
  (4 by default) that every receive drains the adapter into first (up to 64
  transactions without waiting); a full inbox drops the arriving message
  and counts it, queued requests expire (see SB18). `DELIVERY` is
  `DropNewest` with per-sender order. Publications carry the sender's 8-bit
  sequence, and the gap is exact per sender: messages lost on the bus or
  dropped by the inbox or by a full adapter show up in the next accepted
  sample's gap; a repeated sequence is a duplicate and dropped —
  `smbus::node::tests::sb8_inbox_keeps_arrival_order_per_kind_and_drops_the_newest`,
  `sb8_queued_requests_expire_on_their_deadline`; `tests/smbus.rs`:
  `sb9_smbus_overload_matches_declared_delivery`, `sb9_smbus_gap_is_reported`
  (inbox drops), `sb11_full_and_detached_targets` (adapter drops),
  `sb12_duplicate_single_block_is_delivered_once` *(smbus)*.
- [x] SB9 The SMBus node passes every conformance case for the traits it
  implements, between nodes on a simulated multi-master bus whose target
  adapters follow the `I2cTarget` contract: round trip, `request_with`
  timeout honoured on the node's own clock (no caller-side wrapper), handler
  errors, caller identity (the requester's SMBus sender id, no principal,
  the deadline propagated), overload matching `DropNewest` on the 4-entry
  inbox, exact gaps, and discovery as `PubSubDiscovery` over a split node
  (announce/withdraw, goodbye, expiry); `Gather` is not implemented —
  `tests/smbus.rs`: `sb9_smbus_*` *(smbus)*.
- [x] SB10 Two masters streaming 300-byte publications (11 blocks each) at
  once interleave their blocks on the bus and both arrive intact; with
  contention modelled, the master that starts while the other's block is on
  the bus loses arbitration, backs off and retries, and both messages
  arrive — `tests/smbus.rs`:
  `sb10_interleaved_masters_stream_large_messages`,
  `sb10_contending_masters_back_off_and_both_deliver` *(smbus)*.
- [x] SB11 Over the bus, the retry bounds hold: 7 lost arbitrations still
  deliver on the 8th write, 8 give up with `ArbitrationLost`; a request to
  an absent or full node is written 3 times then fails with `NoAcknowledge`;
  a publication nobody hears takes one write and is counted as unheard;
  broadcast data NACKs are retried then reported; a bus error propagates —
  `tests/smbus.rs`: `sb11_arbitration_retries_are_bounded`,
  `sb11_nacks_and_bus_errors`, `sb11_full_and_detached_targets` *(smbus)*.
- [x] SB12 A block corrupted on the bus fails its PEC and is dropped and
  counted, the message it belonged to is never delivered, the next one is
  and reports the loss as its gap; a block delivered twice is ignored, and a
  single-block publication delivered twice is delivered once —
  `tests/smbus.rs`: `sb12_pec_corruption_drops_the_block_and_the_message`,
  `sb12_duplicate_single_block_is_delivered_once` *(smbus)*.
- [x] SB13 `Target::Node` reaches exactly that node and the handler sees the
  requester's address; requests and replies of several blocks (400 and
  450 bytes) stream both ways; a reply larger than the caller's buffer is
  `BufferTooSmall`; a request over `M` is refused before anything is
  written — `tests/smbus.rs`: `sb13_targets`,
  `sb13_large_requests_and_replies_stream` *(smbus)*.
- [x] SB14 Publications that arrive while `request_with` waits are queued in
  order and returned by `recv` afterwards with their sender; a request that
  reaches a node while it waits for its own reply is queued and answered by
  its next `serve_one` (every node is requester and responder) —
  `tests/smbus.rs`:
  `sb14_publications_during_a_request_are_queued_in_order`,
  `sb14_requests_arriving_while_waiting_are_served_next` *(smbus)*.
- [x] SB15 `Split` borrows a node as `SmbusTx` (publisher) and `SmbusRx`
  (subscriber) sharing the clock and configuration by reference, without
  `RefCell`: one task publishes while another waits in `recv`; `Subscribe`
  hands out a filtered view that skips other keys —
  `tests/smbus.rs`: `sb15_split_publishes_while_subscribed`,
  `sb15_subscribe_filters_keys` *(smbus)*.
- [x] SB16 `smbus` and `smbus,postcard` build for `thumbv6m-none-eabi`
  without `std`, pull in no cloud dependency and enable no host feature, and
  no host feature set enables `smbus`; clippy is clean for that target —
  `scripts/check-features.sh` (F1 sets `smbus`, `smbus,postcard`; `smbus`
  in the embedded feature list),
  `cargo clippy -p middleware --no-default-features --features smbus --target thumbv6m-none-eabi -- -D warnings`.
- [ ] SB17 On hardware (not written, not regression-tested): `I2cTarget`
  adapters for embassy-rp's I2C target driver (RP2040, general call
  enabled) and for esp-hal's target mode, and a run of two or more boards
  on one bus with pull-ups, exercising arbitration between real masters.
  Open.
- [x] SB18 Request admission is bounded by the node, not by the requester:
  requests occupy at most `Q - 1` inbox entries (`Q` must be at least 2),
  so a publication always finds room; a queued request is dropped once it
  has waited the smaller of its claimed deadline and
  `Config::with_max_request_queue_ms` (default: the node's default request
  timeout), so a deadline of days cannot park it; a node configured with
  `Config::serving(false)` drops every request on arrival, counts it and
  writes no reply (the requester times out; a refusal reply would make the
  receive path transmit on any master's behalf), and its `serve_one` fails
  with `NotServing` —
  `smbus::node::tests::sb18_requests_leave_an_inbox_entry_for_publications`,
  `sb18_queue_residency_is_capped_by_the_node`,
  `sb18_config_admission_defaults`; `tests/smbus.rs`:
  `sb18_request_flood_cannot_starve_publications`,
  `sb18_a_node_that_does_not_serve_refuses_requests` *(smbus)*.

### Example application (`examples/thermostat`, APP…)

The README's walkthrough is this crate: one application written against
the traits and wired for a microcontroller, a POSIX process and an Istio
mesh. The README's "Gaps" list is what it shows is missing.

- [x] APP1 The messages, the application and the board wirings (a serial
  link, `zenoh_lite`) build with `postcard` for `thumbv6m-none-eabi`,
  `thumbv7em-none-eabihf` and `thumbv8m.main-none-eabihf` without `std`, a
  host feature, a cloud crate or `prost` —
  `scripts/check-features.sh` (APP1).
- [x] APP2 Protobuf on a board is where the README says it is: the
  `prost` feature does not compile for `thumbv6m-none-eabi`, and the board
  wirings build with it for the other two targets —
  `scripts/check-features.sh` (APP2).
- [x] APP3 The handler is a pure `Handler` (key, body, range, caller,
  store failure), the messages' protobuf bytes are the schema in the docs
  and differ from their postcard bytes, and the loop serves and reports
  over the in-process backend with either codec —
  `examples/thermostat/tests/app.rs`.
- [x] APP4 Every wiring takes a set point in one process on loopback: the
  board over a serial pipe, the board's Zenoh client against a `zenoh`
  session, the POSIX daemon found by browsing with its set point in a
  `FileKv`, and the `mw-service` declaration, which admits the operator's
  SPIFFE ID and refuses another —
  `examples/thermostat/examples/three_wirings.rs`
  (`tests::every_wiring_takes_a_set_point`);
  `examples/thermostat/tests/bins.rs` (the two binaries as processes, the
  daemon's settings).
- [x] APP5 Every Rust block in the README is an excerpt still present in
  the file it names, or is marked as a sketch —
  `examples/thermostat/tests/readme.rs`.
- [ ] APP6 The board wirings linked into a firmware image and run on
  hardware; the mesh service applied to a cluster behind a sidecar.

## Device platform: ESP base firmware, WASM payloads, web tooling

A base firmware is flashed once onto an ESP32, ESP32-S3, ESP32-C3 or ESP8266
from the browser, or onto a Raspberry Pi Pico (RP2040) or Pico 2 (RP2350)
as a UF2 file, or onto a BigTreeTech EBB42 (STM32G0B1) over SWD or USB DFU.
Afterwards, application logic ships as WASM payloads loaded over the
same serial port, through a USB-serial bridge chip (CP2102, CH340, FTDI),
the chip's native USB-Serial-JTAG, or the RP chips' USB CDC-ACM port.
A Linux host (a Raspberry Pi) runs the same base firmware core as a
process, `mw-posix-node`, behind an in-process gateway (see "Linux payload
host"). Payloads talk to the world through the middleware ABI in
`wasm_abi`.

Heap policy: the no-heap rule applies to the `middleware` crate. A base
firmware may use a global allocator for the payload interpreter only,
because WASM linear memory and the wasmi interpreter (`wasm-host`, `no_std`
with `alloc`) require one: on ESP `esp-alloc`; on the RP2350
(`firmware-rp/`) a fixed 384 KiB `.bss` arena behind
`linked_list_allocator`, which nothing but the interpreter allocates from,
and a payload starts only when its bound (`Limits::heap_needed`) plus
margin is free, the same check as on ESP. The RP2040 build has no payload
runtime (wasmi needs CAS atomics and `alloc::sync::Arc`, which the
Cortex-M0+ target lacks), so RP2040 firmware still has no heap at all.

### Serial protocol and loader (`serial`, `loader`, `wasm_abi`)

- [x] S1 COBS framing round trips arbitrary bytes, including long zero-free
  runs, and rejects malformed encodings — `serial::cobs::tests::*`.
- [x] S2 Frames (request, response, publish) carry a CRC-16 and round trip;
  corrupt, truncated, oversized and unknown frames are rejected —
  `serial::frame::tests::every_kind_round_trips_through_the_wire`,
  `corrupt_frames_are_rejected`, `oversized_frames_are_rejected`.
- [x] S3 Non-frame bytes on the line (ROM boot banners) are skipped —
  `serial::frame::tests::splitter_finds_frames_amid_noise`,
  `serial::link::tests::request_skips_noise_and_stale_responses`.
- [x] S4 `SerialLink` implements request/response with correlation ids,
  publish/subscribe and a responder over any `embedded-io-async` stream —
  `serial::link::tests::*`.
- [x] S5 The loader accepts an image only when chunks arrive in order, fit
  the declared length and the CRC-32 matches; any violation abandons the
  transfer — `loader::tests::complete_transfer_activates`,
  `out_of_order_oversized_and_corrupt_transfers_fail`.
- [x] S6 System commands and `sys/info` encode and parse symmetrically;
  application keys pass through, unknown `sys/` keys are `NotFound` —
  `loader::tests::commands_round_trip_through_parse`,
  `parse_rejects_bad_bodies_and_passes_app_keys`, `device_info_round_trips`.
- [x] S7 The payload ABI (imports, exports, error codes, bounds checks) is
  defined once in `wasm_abi` — `wasm_abi::tests::*`.
- [x] S8 (0.6) `sys/board` (empty request) answers the board the firmware
  was built for, as `loader::BoardInfo`: `[ver u8=1][abi u16][max_image
  u32][max_memory u32][gpio u64][reserved u64][input_only u64][strapping
  u64][adc u64][pwm_max_bits u8][flags u8: runtime|usb_jtag|pwm_ref_tick]
  [uart_tx u8][uart_rx u8][n_pwm u8][pwm_pins…]`, little-endian, bit `n` of
  a mask for GPIO `n`, `pwm_pins[2·timer + channel]`; at most 96 bytes
  (40 PWM pins), so it fits the firmware's 128-byte reply. A host checks
  its pin assignment against it before sending a payload; firmware before
  0.6 answers `NotFound` —
  `loader::tests::board_info_round_trips`, `board_info_golden_bytes`, `commands_round_trip_through_parse`, `parse_rejects_bad_bodies_and_passes_app_keys`; `firmware` `dispatch::tests::s8_board_reports_profile`, `chip::tests::s8_board_info_matches_profile`; `protocol-wasm` `decodeBoardInfo` (`web/test/protocol.test.ts`: "decodes the bsp_export --wire fixture (ESP32-S3)"); `mwctl board` (`device::tests::board_is_decoded_or_not_found_on_older_firmware`, `report::tests::board_lists_pin_classes_and_pwm_table`).
- [x] S8 Publications that arrive while `request_with` or `serve_one`
  waits are kept, in order, in the link's inbox of `I` bytes (const
  generic, default `INBOX_BYTES` = one maximal raw frame + 2; each entry
  costs its raw frame + 2 bytes) and returned first by `recv`, `try_recv`,
  a `Filtered` view, `SerialRx` and `next_frame`. A publication that does
  not fit is dropped and counted (`inbox_dropped`); a buffer too small for
  a queued one keeps it; `I = 0` keeps nothing. `DELIVERY` is
  `DropNewest` with per-sender order (was `Block`): the inbox drops the
  arriving publication, and a UART without flow control drops what
  overruns its driver; nothing older is dropped for something newer. No
  gaps are reported (no sequence numbers) —
  `serial::link::tests::s8_publications_during_request_are_kept_in_order`,
  `s8_publications_during_serve_one_are_kept`,
  `s8_full_inbox_drops_the_newest_and_counts`, `s8_zero_inbox_keeps_nothing`,
  `s8_small_buffer_keeps_a_queued_publication`,
  `s8_filtered_view_and_next_frame_take_the_inbox_first`,
  `delivery_is_drop_newest_in_order`; `tests/serial.rs`:
  `s8_publications_during_a_request_reach_recv_in_order`,
  `s8_inbox_overflow_drops_the_newest`,
  `s8_request_after_a_timeout_still_works` *(serial)*.
- [x] S9 `SerialLink::with_peer` names the link's peer: received samples
  carry it as `SampleMeta::sender` and `serve_one` handlers see it as
  `RequestMeta::sender` (no principal, no deadline); without it both are
  `None` — `serial::link::tests::s9_peer_is_the_sender_of_samples_and_requests`,
  `s9_without_a_peer_meta_is_empty`.
- [x] S10 `sys/info` may end with the device's 8-byte node id
  (`DeviceInfo::node`, a `SenderId`; 81 bytes at most before S12). Every decoder
  reads the fields it knows and ignores trailing bytes, so 0.4 hosts read
  0.5 devices and 0.5 hosts read 0.4 devices (`node: None`). Checked:
  `DeviceInfo::decode` (used by `mwctl`, `protocol-wasm` and so the web
  page, the ESP8266 tests and conagotchi's `badge-mw`) —
  `loader::tests::s10_device_info_carries_a_trailing_node_id`,
  `device_info_round_trips`; `protocol-wasm` `loader::tests::info_round_trips_and_names_statuses`;
  `mwctl` `device::tests::info_decodes_a_protocol_only_esp8266` (its fake
  sends the node id), `report::tests::info_notes_protocol_only_firmware`.
- [x] S11 The serial link passes every conformance case for the traits it
  implements (request/response, pub/sub, and discovery as
  `PubSubDiscovery` over a split link), over an in-memory fake link pair
  whose pub/sub direction is lossy like a UART without flow control.
  `timeout_is_honoured` runs with the caller-side `Bounded` wrapper the
  link's docs prescribe (the link has no clock); `Gather` is not
  implemented (one peer) — `tests/serial.rs`: `k15_serial_*` *(serial)*.
- [x] S12 `sys/info` may continue after the node id with a capability
  bitset (`DeviceInfo::caps`, `loader::Caps`, `u32` little-endian;
  `MAX_INFO_LEN` 85): bit 0 `Caps::SERVE` says requests on keys the
  payload serves reach its `on_request` (M7), the other bits are reserved,
  sent as 0 and kept by decoders. The ABI version says what the runtime
  links; the bit says what the shell does with it (an ABI 5 firmware
  without routing links `serve` but answers its keys `NotFound`). An
  empty set is not sent, so a 0.5 device's response is unchanged; a
  missing or cut bitset decodes as none; capabilities are only sent after
  a node id (`encode` refuses them without one). Decoders checked: the
  middleware's own (`DeviceInfo::decode`, used by `mwctl`, which prints
  "requests: routed to the payload (serve)", by `protocol-wasm`, which
  gives the page `caps` and `serves`, and by the ESP8266 tests, whose
  firmware sends none); conagotchi's `badge-mw` constructs `DeviceInfo`
  and needs `caps: Caps::NONE` when it next moves to this middleware
  (it builds from tag v2026.10.31 today) —
  `loader::tests::m7_device_info_carries_trailing_capabilities_after_the_node_id`,
  `s10_device_info_carries_a_trailing_node_id`; `protocol-wasm`
  `loader::tests::info_round_trips_and_names_statuses`; `mwctl`
  `device::tests::info_decodes_a_protocol_only_esp8266`,
  `report::tests::info_notes_protocol_only_firmware`;
  `web/test/protocol.test.ts`: "round-trips sys/info"; esp-base
  `dispatch::tests::e17_info_ends_with_the_node_id_and_old_decoders_ignore_it`,
  `info_reports_device`; rp-base
  `requests::tests::m7_without_the_runtime_sys_info_reports_no_capability`;
  `firmware-esp8266/test.sh`.

### WASM runtime (`wasm-host`)

- [x] W1 Loads a module, rejecting imports not in `wasm_abi::IMPORTS` or with
  wrong signatures, and a missing `memory` export —
  `wasm-host/tests/runtime.rs`: `w1_accepts_module_using_every_import`, `w1_rejects_unknown_import`, `w1_rejects_wrong_import_signature`, `w1_rejects_missing_memory`, `w1_rejects_bad_export_signature_and_garbage`, `w1_extra_exports_and_start_function_are_accepted`; `abi::tests::imports_must_be_known_functions_with_exact_signatures`.
- [x] W2 Runs `init`, `tick` on the requested period, and `on_message` for
  subscribed keys via `mw_alloc` —
  `w2_init_runs_once_on_load`, `w2_tick_runs_on_requested_period`, `w2_set_tick_zero_disables_and_tick_without_schedule_is_noop`, `w2_deliver_runs_on_message_for_exact_subscribed_keys`, `w2_alloc_refusal_means_not_delivered`, `abi::tests::tick_schedule_wraps_and_skips_missed_ticks`.
- [x] W3 Host imports validate pointers, pins, keys (no `sys/`), and the
  subscription limit, returning `AbiError` codes rather than trapping —
  `w3_imports_return_error_codes_instead_of_trapping`, `w3_subscription_limit_returns_no_resources`, `w3_log_truncates_at_max_log`, `abi::tests::keys_reject_sys_and_malformed`, `gpio_arguments_are_range_checked`, `link::tests::publish_checks_bounds_size_and_key`.
- [x] W4 Each call is fuel metered; an infinite loop traps and is reported,
  without hanging the host —
  `w4_infinite_loop_runs_out_of_fuel_and_poisons_payload`, `w4_infinite_loop_in_init_fails_load`, `w4_fuel_is_refilled_before_every_call`, `w4_other_traps_are_reported`.
- [x] W5 Memory is capped by a configurable byte limit (`Limits::bytes`,
  `Limits::pages`), at load (initial memory) and on `memory.grow`, for
  modules with 64 KiB pages and with 1-byte pages (custom-page-sizes) —
  `w5_limits_constructors_are_byte_based`, `w5_memory_grow_beyond_cap_fails`, `w5_initial_memory_over_cap_is_rejected`, `w5_one_byte_page_module_within_cap_loads_and_grows_to_it`, `w5_one_byte_page_module_over_cap_is_rejected`, `abi::tests::memory_cap_is_checked_in_bytes`, `abi::tests::initial_memory_bytes_reads_both_page_sizes`, `abi::tests::initial_memory_bytes_rejects_malformed_and_saturates`.
- [ ] W6 `no_std` + `alloc`; builds for the ESP targets and `wasm32`.
  Partial: builds for `wasm32-unknown-unknown`, `xtensa-esp32-none-elf`,
  `xtensa-esp32s3-none-elf`; fails on `riscv32imc-unknown-none-elf`
  (ESP32-C3 has no CAS atomics, wasmi needs `Arc`). Decision: wasmi is the
  only engine; the C3 firmware builds without the runtime (it installs and
  stores payloads but cannot run them).
- [x] W7 The desktop simulator runs a payload against a fake device —
  `tools/payload-sim/tests/sim.rs`: `w7_runs_payload_against_fake_device_in_virtual_time`, `w7_real_time_ticks`, `w7_reports_traps_and_load_errors`.
- [x] W8 When `init` traps, `Payload::load` returns `LoadError::Init { trap,
  log }` with the log lines `init` emitted before the trap, bounded to the
  last `INIT_LOG_LINES` (8) lines of at most `MAX_LOG` bytes, with a count
  of dropped earlier lines; the lines still reach `Device::log`, and the
  error's `Display` includes them. `payload-sim` prints them before the
  error —
  `wasm-host/tests/runtime.rs`: `w8_init_trap_returns_the_lines_logged_before_it`, `w8_init_log_is_bounded_to_the_last_lines`, `w8_init_lines_still_reach_the_device`; `error::tests::init_log_keeps_the_most_recent_lines`, `error::tests::init_error_display_includes_the_log`; `link::tests::log_is_recorded_while_init_runs`, `link::tests::log_rejects_bad_pointer`; `tools/payload-sim/tests/sim.rs`: `w8_prints_init_log_before_the_init_trap`.
- [x] W9 `Payload::tick` returns `Result<Ticked, Trap>` reporting whether
  the `tick` export ran: `Ran`, `NotDue`, `Disabled` (no period set) or
  `NoTickExport`; the decision is the pure `abi::tick_decision` —
  `abi::tests::w9_tick_decision_reports_why_nothing_ran`; `wasm-host/tests/runtime.rs`: `w9_tick_reports_whether_it_ran`, `w2_tick_runs_on_requested_period`, `w2_set_tick_zero_disables_and_tick_without_schedule_is_noop`.
- [x] W10 A payload that starts cannot exhaust the heap later. wasmi
  translates every function eagerly at load (`Compiled::new`), so no
  translation allocates during a call; the value stack is capped and
  allocated once in full (`Limits::max_stack_bytes`, default 4 KiB) and
  the call depth capped (`Limits::max_call_depth`, default 32), both
  trapping with a stack overflow instead of growing; the DMA copy buffer
  and subscription list are reserved at load. `Limits::heap_needed(wasm)`
  bounds the heap from compiling to the last call (the larger of the
  compile phase, image included, and the run phase, image freed; model and
  constants in `wasm_host::heap`; `Limits::load_heap_needed(image_len)` is
  the same bound for any image of that length), and covers the measured
  peak of every example payload. The ESP base firmware reads the image,
  sizes the bound from it, loads in two steps (compile, free the image,
  instantiate) and refuses a start when the free heap is below that bound
  plus `start::HEAP_MARGIN`, logging the free and needed bytes —
  `tools/payload-sim/tests/heap.rs` (every example under the badge's
  limits, and `cam_jpeg_view`'s byte-page deploy build: bound >= measured
  compile, instantiate and run peaks; `cam_jpeg_view` must decode a
  frame); `wasm-host/tests/alloc.rs` (after the deepest call, 398 calls
  allocate nothing; the frame list's growth stays within its share);
  `wasm-host/tests/runtime.rs`:
  `w10_call_depth_is_capped_by_limits`, `w10_value_stack_is_capped_by_limits`,
  `w10_compile_then_instantiate_equals_load`, `w10_heap_bound_counts_every_limit`,
  `w4_fuel_stats_record_every_call` (the first call costs no more fuel
  than the second); `heap::tests::w10_*`; esp-base `start::tests::w10_*`.
  Measured on a 32-bit host (i686: `cargo test -p payload-sim --release
  --test heap --target i686-unknown-linux-gnu`, not part of the gates),
  the bound's target width: `cam_jpeg_view`'s deploy build (25.7 KB
  image, 48 128 bytes of memory) peaks at 153.6 KB and is bounded at
  160 195 bytes (164 291 with the margin), which the badge's 188 KB free
  after boot covers with 24 KB to spare; its 64 KiB-page build is bounded
  at 177 589; `cam_view` (11.0 KB) peaks at 135.3 KB, bound 137 153. (At
  30.9 KB and a 64 KiB page, `cam_jpeg_view` needed 195 886 bytes and the
  badge refused it.)
- [x] W12 The heap bound charges linear memory at what the module can
  reach: the smaller of the host's cap and the module's declared maximum
  (`abi::memory_reach`, read from the memory section with
  `abi::memory_decl`; the cap when there is no maximum or the section is
  malformed). wasmi enforces the declared maximum on `memory.grow`, so a
  1-byte-page module with initial = maximum is charged exactly its memory
  — `abi::tests::w10_memory_decl_reads_the_declared_maximum`,
  `abi::tests::w10_memory_reach_is_the_smaller_of_cap_and_declared_maximum`;
  `wasm-host/tests/runtime.rs`:
  `w10_heap_bound_charges_the_declared_maximum_not_the_cap` (also checks
  that growing past the declared maximum fails under a larger cap);
  esp-base `start::tests::w10_holding_the_image_credits_it_back` (the
  firmware checks again with the image read, crediting its buffer).
- [x] W13 Refused and failed starts return every byte of heap: a start
  refused after the image was read, a compile error, a compiled module
  dropped, an `init` trap and a load followed by a stop, repeated 20
  times, leave exactly the heap in use before them —
  `wasm-host/tests/alloc.rs` (`refused_and_failed_starts_return_every_byte`,
  counting allocator). On the badge the free heap still moved by 1 248
  bytes between two refused starts (188 632 → 187 384, a new image
  uploaded between them, the ESP32-CAM streaming): neither the refusal,
  which allocated nothing, nor the upload path (heapless, no allocation)
  holds heap. ESP-NOW reception does: esp-radio queues each received
  frame as a `Box<[u8]>` in a `VecDeque` of up to 10 entries, whose
  capacity grows (4, 8, 16) and is never given back, and the Wi-Fi driver
  allocates its dynamic RX buffers per frame. Under a flood the free heap
  therefore moves by a few KB from one reading to the next; the start
  check's margin and headroom must cover it.
- [ ] W11 A firmware crash during a payload's run does not repeat on the
  next boot (skip the autostart after a crash). Not implemented: on the
  ESP chips `esp-backtrace` halts after a panic rather than resetting, so
  there is no boot loop, but a manual reset autostarts the same payload
  again. Doing this needs a flag that survives the reset (RTC fast memory
  or a field in the payload slot header written before the autostart and
  cleared once it has run for a while) and a panic handler that resets
  instead of halting; RTC `persistent` statics need `unsafe` access in
  esp-hal 1.2, and a flash write per boot wears the header sector, so it is
  left as a follow-up. W10 removes the known cause (heap exhaustion after
  a start).

### Small interpreter (`wasm-micro`)

A second WASM interpreter, written for parts where wasmi does not fit (the
micro:bit v2's 512 KB of flash) or does not build (no CAS atomics: RP2040,
ESP32-C3). Safe Rust only, `no_std`, the allocator optional (feature
`alloc`, on by default), one optional dependency (`libm`, feature `float`). `wasm-host` can run on it instead of wasmi (WM6
to WM9); no board has run it yet.

- **In place.** `Module` holds the image (borrowed or owned) and interprets
  its bytes as they are; nothing is translated. Kept in RAM: four bytes per type, eight per
  function, eight per `block`, `if` and `else` (the branch table, built in
  one pass at load), the linear memory and three fixed stacks from `Limits`
  (defaults: 1024 value slots, 64 calls, 256 open blocks, about 12 KB).
- **No validator.** Every stack, local, global, table and memory access is
  bounds-checked when it happens, so an ill-typed module traps
  (`Error::Invalid`) or computes garbage in its own sandbox; it cannot reach
  the host. It is not *rejected*, which is the difference from wasmi with
  `validate`: a host that needs rejection validates before the device.
- **Scope.** WebAssembly 1.0 plus what `rustc` emits for
  `wasm32-unknown-unknown` by default (mutable globals, sign extension,
  saturating float-to-int, multi-value, `memory.copy`, `memory.fill`), and
  one-byte pages (custom page sizes, as `build-byte-pages.sh` links).
  Refused at load: non-function imports, more than one memory or table,
  `memory.init`, `table.*`, `ref.*`, SIMD, threads, tail calls, exceptions,
  GC, 64-bit memories.
- **Less than a page.** `Limits::memory_bytes` caps the bytes backing linear
  memory below the declared 64 KiB pages; the rest traps on access.
- **Size** (whole probe binary for `thumbv7em-none-eabihf`: load,
  instantiate, one import, two calls; fat LTO, allocator and runtime
  included). wasmi 2.0.3 with `validate`: 476 KB at `opt-level = "s"`,
  372 KB at `"z"`. `wasm-micro`: 21.5 KB / 17.2 KB, and 29.8 KB / 25.2 KB
  with `float`. Speed has not been measured; decoding in place is expected
  to be slower than wasmi's translated code.

- [x] WM1 Runs the specification testsuite's core files: 24163 assertions
  pass, none fail; modules outside the scope above and
  `assert_invalid`/`assert_malformed` are skipped. The suite is not
  vendored: `WASM_TESTSUITE=<checkout> cargo test -p wasm-micro --features
  float --test spec` (without the variable the test only says so).
- [x] WM2 Host imports by index with arguments and results in place, memory
  visible to the host; fuel, call depth and stack limits end a call with an
  error and leave the instance usable —
  `wasm-micro/tests/interp.rs`: `host_imports_see_arguments_memory_and_return_results`,
  `fuel_stops_a_loop_and_the_instance_survives`,
  `runaway_recursion_hits_the_frame_limit`.
- [x] WM3 Memory backing below a page; growth bounded by the declared and
  the configured maximum — `memory_backing_can_be_smaller_than_a_page`,
  `memory_grows_to_the_smaller_of_both_maxima`.
- [x] WM4 Features outside the scope fail at load; ill-typed and corrupted
  modules never panic (30000 corrupted variants of one module, overflow
  checks on) — `features_outside_the_scope_are_refused_at_load`,
  `ill_typed_modules_trap_instead_of_misbehaving`,
  `corrupted_modules_never_panic`.
- [x] WM5 Builds for targets without CAS atomics (`thumbv6m-none-eabi`,
  `riscv32imc-unknown-none-elf`); every example payload in `payloads/` loads
  and runs `init` against a host that answers 0
  (`cargo run -p wasm-micro --example probe -- init <files>`). Checked by
  hand, not in CI.
- [x] WM6 `wasm-host` runs on either interpreter, chosen by feature: `wasmi`
  (default) or `micro` (`micro-float` adds float arithmetic); with both
  enabled wasmi is used, and `wasm_host::BACKEND` names the one in use. The
  ABI, `Device`, limits and channels are shared; each backend is one file
  (`wasm-host/src/backend/`). On `micro` the module keeps a copy of its
  image (a `wasm_micro::Module` can own or borrow it), imports dispatch
  through one handler per import to the same `*_call` functions, and the
  heap bound has its own model (`heap_micro.rs`): exact from
  `wasm_micro::footprint` with the image at hand, the densest possible
  index without. Differences a host sees on `micro`: no load-time
  validation (see above), fuel counted per instruction, other trap and
  load messages.
  The whole `wasm-host` suite passes on both
  (`cargo test -p wasm-host`, and with `--no-default-features --features
  micro` or `micro-float`); three tests in `tests/runtime.rs` branch on
  `BACKEND` (`w1_rejects_unknown_import`,
  `w10_heap_bound_counts_every_limit`,
  `w10_heap_bound_charges_the_declared_maximum_not_the_cap`);
  `backend::tests::every_abi_import_has_a_handler_and_nothing_else_does`.
- [x] WM7 Every example payload behaves the same on `micro` in the
  simulator: `cargo test -p payload-sim --no-default-features --features
  micro` (all of its tests, the JPEG decode of `r14` included;
  `bench_fuel_constants_match_the_measured_steps` compares the payload's
  wasmi fuel constants on wasmi only). `tests/heap.rs` measures the heap on
  it: `cam_jpeg_view` (26.5 KB image) keeps a 30.0 KB module where wasmi
  keeps 127 KB (64-bit host), and the bound covers every payload.
- [x] WM8 Both backends build for every platform architecture
  (`scripts/check-wasm-backends.sh`, `just provision wasm`):

  | target | platforms | wasmi | micro |
  |---|---|---|---|
  | `x86_64-unknown-linux-gnu` | posix-node, tools | yes | yes |
  | `aarch64-unknown-linux-gnu` | KD240, Raspberry Pi | yes | yes |
  | `wasm32-unknown-unknown` | browser simulator | yes | yes |
  | `thumbv8m.main-none-eabihf` | RP2350 | yes | yes |
  | `thumbv7em-none-eabihf` | i.MX RT1050, nRF52833 | yes | yes |
  | `xtensa-esp32-none-elf`, `xtensa-esp32s3-none-elf` | ESP32, ESP32-S3 | yes | yes |
  | `thumbv6m-none-eabi` | RP2040 | no (CAS atomics) | yes |
  | `riscv32imc-unknown-none-elf` | ESP32-C3 | no (CAS atomics) | yes |

- [x] WM9 The base firmwares that run payloads build with either: feature
  `wasm-micro` with `--no-default-features` (wasmi stays the default
  through `wasm-host?/wasmi`, so existing build commands are unchanged).
  Flash (`.text`), release builds, not run on hardware:

  | firmware | wasmi | `wasm-micro` |
  |---|---|---|
  | rp-base, RP2350 (`./build.sh rp2350 --no-default-features --features wasm-micro`) | 688 KB | 223 KB |
  | imxrt-base (`APP_FEATURES=wasm-micro,usb,eth ./build.sh app`) | 781 KB | 316 KB |
  | esp-base, ESP32-S3 (`./build.sh esp32s3 --no-default-features --features trust,wasm-micro`) | 1674 KB | 868 KB |
  | esp-base, ESP32 | 1745 KB | 938 KB |

- [x] WM12 `wasm-micro` needs no allocator. All of a module's storage is
  three slices: `u32` words (the index, then the table, three per open
  block, three per call frame), `u64` slots (globals, value stack) and the
  linear memory. `Machine` takes them from the caller on every call
  (`Buffers`; sized by `footprint(..).words(&limits)` and `.slots(..)`),
  so they can be statics; `memory.grow` succeeds while the memory buffer
  has room and a buffer shorter than the declared memory backs the start
  of it. With feature `alloc`, `Module` and `Instance` hold the same
  slices in `Vec`s, over the same interpreter (generic over the memory
  only, entered through two non-generic functions so it is compiled once,
  in this crate). A probe with no allocator in the binary is 21.3 KB of
  flash on a Cortex-M4 and 20.9 KB on a Cortex-M0 (`opt-level = "s"`;
  17.1 and 16.6 KB at `"z"`; about 8 KB more with `float`).
  `wasm-micro/tests/machine.rs`:
  `runs_in_buffers_of_exactly_the_footprint`,
  `buffers_one_short_are_refused`,
  `a_second_module_in_the_same_buffers_sees_nothing_of_the_first`,
  `the_wrong_buffers_fail_without_panicking`; the specification suite and
  every `wasm-host` and payload-sim test still pass on `Instance`;
  `cargo build -p wasm-micro --no-default-features` for
  `thumbv6m-none-eabi`.
- [x] WM14 A payload's host state allocates nothing. `wasm-host/src/fixed.rs`:
  subscribed and served keys are `heapless::Vec`s of `heapless::String`s
  (`SLOT_MAX` and `MAX_SERVES` keys of `MAX_KEY_LEN`), the DMA copy buffer
  a `heapless::Vec<u8, MAX_DMA>`, the channel table and the channel plan
  `MAX_CHANNELS` entries with `MAX_NAME` names, and `init`'s log a ring
  buffer (`fixed::Ring`) of `INIT_LOG_LINES` lines of `MAX_LOG` bytes that
  overwrites its oldest line. All of it is inline in `link::State`:
  12.7 KB on a 64-bit host (`tests/fixed.rs`), and 12.3 KB more static RAM
  in the `wasm-micro` firmwares, where the state sits in a static (on
  wasmi it sits in wasmi's store, on the heap as one block). A resident
  `blink` on `micro` now holds 240 bytes of heap beyond its module, memory
  and stacks (4.7 KB before). Breaking (API): the types of
  `State::{subscriptions, serves, scratch}`, `ChannelTable::{decls,
  resolved}`, `Decl::name`, `BindError`'s names and `Step`'s and
  `Resolved`'s keys; `channels::plan` returns a fixed vector;
  `channels::driver_key` returns `None` for a key that would be too long
  (posix-node skips such a point); `LoadError::Init`'s `log` is a
  `Box<InitLog>`. Still allocated: error values (the text of `LoadError`
  and `Trap::Wasm`, and the log of a failed `init`, boxed after the failed
  payload is freed so that a `LoadError` stays 48 bytes instead of 2.2 KB)
  and the interpreter's storage (WM13).
  `fixed::tests::ring_keeps_the_newest_in_order_and_compares_by_content`,
  `text_cuts_at_a_character_boundary`;
  `tests/fixed.rs::the_inline_state_stays_within_its_budget`; the
  `wasm-host` and payload-sim suites on both backends.
- [ ] WM13 `wasm-host`'s `micro` backend on `Machine`: the image borrowed
  from flash or handed over instead of copied, and the interpreter's
  buffers given by the firmware as statics. With the host state fixed
  (WM14), what would then be left on the heap is error text and what the
  device itself allocates, so the fragmentation and the missing free-bytes
  query found in the RP2040 spike (WM10) stop mattering. To check on a
  board first: the 12 KB state is moved by value while a payload loads,
  which costs main-stack room (not measured).
- [ ] WM10 A payload runtime on the chips wasmi kept out. `wasm-host` with
  `micro` builds for both, but their firmwares do not yet run payloads.
  rp-base on the RP2040, spike (not run on a board): `emballoc` 0.3 as the
  heap where there is no CAS (`linked_list_allocator`'s lock needs it;
  `embedded-alloc` and `talc` need `unsafe` to set up), chosen per target in
  `firmware-rp/Cargo.toml`, and a profile `RP2040_RUNTIME` (160 KiB heap,
  one page, images to 32 KiB).
  `./build.sh rp2040 --no-default-features --features wasm-micro` builds:
  209 KB of flash (138 KB without the runtime), 190 KB of the 264 KB of
  SRAM static. Found: emballoc reports no free bytes, so the start check
  cannot refuse beforehand (`shell/heap.rs`); it is first-fit and the hole
  the caller's image leaves is not reused by linear memory, so on a 64-bit
  host with a 160 KiB arena every example payload loads, runs and unloads
  30 times except `cam_jpeg_view` (26.5 KB image, out of memory; it needs
  168 KiB, its byte-pages build 192 KiB). Handing the image to wasm-host
  instead of copying it would remove both the copy and the hole. esp-base's `wasm` shell code (ADC, LEDC,
  `Hw::payload`) is written for the Xtensa chips and does not compile for
  the ESP32-C3. The micro:bit v2 needs payload storage first.
- [ ] WM11 Run a `wasm-micro` firmware on a board, and measure its speed
  against wasmi there (on the host the simulator's payload tests take about
  the same time on both).

### Payload SDK (`payloads/`)

- [x] P1 A `no_std` Rust SDK wraps the ABI safely (log, publish, subscribe,
  timers, GPIO) and provides the exports — `cargo test -p mw-payload
  --target x86_64-unknown-linux-gnu` in `payloads/` (15 tests: error codes,
  slots, oversized publish, lazy init, delivery buffer, re-entrancy, LogLine,
  GPIO). `unsafe` is confined to `payloads/sdk/src/sys.rs` (FFI imports) and
  the `payload!` export attributes; documented in the crate rustdoc.
- [x] P2 Example payloads (blink, echo) build for `wasm32-unknown-unknown`
  and pass ABI validation in the simulator —
  `cargo build --release` in `payloads/`; `abi-check` tests `rust_*`; blink and echo run in `payload-sim` (blink toggles GPIO 8 every 500 ms, echo republishes `app/echo/in` on `app/echo/out`).
- [x] P4 Payloads can be built with 1-byte pages and a byte-sized linear
  memory (default 16 KiB) for hosts that cannot spare a 64 KiB page; blink
  and echo are built and validated both ways —
  `payloads/scripts/build-byte-pages.sh` (run by `check-all.sh`); `abi-check` tests `rust_examples_with_one_byte_pages`, `default_build_uses_one_64k_page`, `wat_one_byte_page_module_validates`; `payload-sim --memory-bytes 16384` runs the byte-page blink.
- [x] P3 WAT and AssemblyScript templates exercise the same ABI and run in
  the simulator —
  `abi-check` tests `wat_*`; `payloads/scripts/check-all.sh` compiles the AssemblyScript templates and validates them; both AS payloads run in `payload-sim`.
- [x] P5 `mw_payload::payload!` works in a payload crate with
  `#![forbid(unsafe_code)]`: the expansion carries no `#[allow(unsafe_code)]`
  and its `#[unsafe(no_mangle)]` attributes are SDK tokens, which the lint
  does not report in the user crate. Every Rust example is
  `#![forbid(unsafe_code)]` and still exports `init`, `tick`, `mw_alloc`,
  `on_message` and `on_irq` —
  `abi-check` test `p5_forbid_unsafe_code_examples_export_the_abi` (run by `check-all.sh` after the release build).
- [x] P6 The byte-page payload build is reproducible: `build-byte-pages.sh`
  remaps the home directory, the cargo registry and the repository with
  `--remap-path-prefix`, gives the wasm32 crates a `-C metadata` derived
  from their path-normalized rustc command lines
  (`scripts/rustc-stable-metadata.sh`: cargo hashes the absolute path of
  the out-of-workspace `middleware` dependency into the crate hashes,
  which order generic instantiations), and builds from two different
  directories are byte-identical —
  `payloads/scripts/check-reproducible.sh` (blink, echo, cam_view, periph_demo, cam_jpeg_view, bench and cam_ov2640_stream, run by `check-all.sh`).
- [x] P7 The SDK cannot panic on its own paths: `LogLine` (append, decimal
  numbers dropped whole when they do not fit, `log` without re-validating
  UTF-8) and the `on_message` delivery copy use checked access only, so a
  payload that logs through them links none of core's panic formatting
  (`panic_fmt`, `Display for usize`, `str::from_utf8`): blink 5 467 → 1 972
  bytes, cam_jpeg_view 30 878 → 25 714 —
  `mw-payload` `logline::tests::*` (`a_number_that_does_not_fit_is_dropped_whole`);
  `abi-check` `p7_sdk_payloads_link_no_panic_formatting`.
- [x] P8 A benchmark payload (`bench`) measures a host's interpreter speed
  in fuel per second with workloads of known fuel cost: alternating steps,
  1 ms apart, of integer mixing over a 4 KiB table (196 564 fuel) and
  `mw-jpeg` decoding the fake camera's 240×240 frame 4 MCUs at a time
  (62 steps, 12 786 673 fuel per frame), each timed with `now_us`; every
  5 s it logs steps, average and largest step time and the implied fuel
  rate per workload, and how many `app/cam/jpeg` messages it was delivered
  (it subscribes and only counts, to load the host as `cam_jpeg_view`
  does). Its heap bound stays below `cam_jpeg_view`'s, so it starts
  wherever the viewer does —
  `bench` `tests::steps_alternate_and_a_frame_takes_the_documented_steps`,
  `tests::mix_is_deterministic_and_touches_the_table`,
  `tests::jpeg_is_the_fake_camera_frame`; `tools/payload-sim/tests/bench.rs`
  (`bench_fuel_constants_match_the_measured_steps`: the constants within
  5 % of the measured fuel, largest step 255 360;
  `bench_starts_wherever_cam_jpeg_view_starts`); `abi-check`
  `p5_forbid_unsafe_code_examples_export_the_abi`; built reproducibly with
  1-byte pages (30 720 bytes of memory) by `check-all.sh`.

### ESP base firmware (`firmware/`)

- [x] E1 Builds for `esp32`, `esp32s3` and `esp32c3` from one source tree
  via cargo features —
  `firmware/build.sh esp32`, `esp32s3`, `esp32c3` release builds; `compile_error!` in `firmware/src/lib.rs` unless exactly one chip feature is set when the shell is built.
- [ ] E2 Serves the protocol on UART0 (bridge chips) on all chips and on
  USB-Serial-JTAG on S3 and C3. Implemented (`firmware/src/shell/board.rs`,
  `link.rs`) and builds. Hardware evidence so far: UART0 behind a CH340 on an
  ESP8266EX (`firmware-esp8266`, 2026-10-25): `mwctl info`, `upload`,
  `reset` + `monitor` and `start` all ran against `/dev/ttyUSB0`, including
  recovery from the ROM's 74880-baud boot output. USB-Serial-JTAG on an
  ESP32-S3: the O10/O19 runs claimed and uploaded over `/dev/ttyACM0`
  (the S3's own USB). Still open: UART0 on an ESP32 and USB-Serial-JTAG
  on a C3.
- [x] E3 Answers `sys/info`; installs payloads with the loader into a flash
  region, verifying CRC-32; the payload survives reboot —
  `firmware` core tests `dispatch::tests::info_reports_device`, `full_transfer_installs_then_start_and_stop`, `abandoned_transfer_keeps_installed_payload`, `oversized_begin_from_idle_keeps_installed_payload`, `resent_last_chunk_is_acknowledged_without_rewriting`; `store::tests::installed_image_survives_reopen_and_verifies`, `interrupted_transfer_keeps_previous_image`, `corruption_is_detected`, `limits_and_ordering_are_enforced` (RAM flash model; silicon untested).
- [x] E4 Starts the stored payload on boot and on `sys/payload/start`; stops
  on `sys/payload/stop`; publishes status and log lines —
  `dispatch::tests::start_requires_an_installed_image`, `begin_while_running_stops_and_erases`, `storage_failure_and_traps_update_status`, `start_without_runtime_is_refused_but_loader_works`, `tick_delay_handles_wrap`.
- [x] E5 Bridges payload publish/subscribe to the serial link and GPIO to
  the chip, refusing pins used by flash, USB or the console UART —
  `chip::tests::console_uart_pins_are_reserved`, `flash_psram_and_usb_pins_are_refused`, `missing_pins_are_invalid`, `esp32_input_only_pins_refuse_output`, `general_purpose_pins_are_allowed`; `dispatch::tests::publications_route_only_to_running_subscribed_payloads`. Runs payloads on ESP32 and ESP32-S3 only; the C3 has no runtime.
  From 0.5 the same two chips also bridge the ABI 3 PWM and ADC imports,
  on fixed pins that are never flash, USB or console pins (X9, X12); a pin
  held by PWM or the ADC is refused to plain `gpio_*` like an SPI or UART
  pin (X13).
- [x] E6 Produces merged flash images per chip for the web flasher —
  `firmware/build-images.sh` writes `web/public/firmware/{esp32,esp32s3,esp32c3}.bin` and `manifest.json`. It also builds the Pico UF2s for U19 (`rp2040`, `rp2350`), which are, like the `.bin` images, build output and not committed.
- [x] E14 (0.6) Each chip profile has a strapping-pin mask (ESP32 GPIO
  0/2/5/12/15, ESP32-S3 0/3/45/46, ESP32-C3 2/8/9, ESP8266 0/2/15). Strapping
  pins stay usable by payloads (`check_pin` allows them); hosts warn, as
  ESPHome does with `ignore_strapping_warning`. The PWM pins avoid them —
  `chip::tests::e14_strapping_pins_per_chip_are_allowed`; `periph::pwm::tests::x9_pwm_pins_avoid_strapping_flash_usb_console_adc1_and_i2c` (uses the mask instead of a hand list).
- [ ] E15 (0.6) Board support packages: `cargo run --example bsp_export --
  <chip>` prints the chip's `mw-bsp/1` JSON (`format, chip, firmware, abi,
  runtime, maxImage, maxMemory, console {usbJtag, uartTx, uartRx}, pins
  {gpio, reserved, inputOnly, strapping, adc1}, pwm {maxBits, refTick, table
  [{timer, channel, gpio}]}`) from the same `Profile` that `sys/board`
  serves, and `--wire` the `sys/board` body as hex (the golden fixture
  `web/test/fixtures/esp32s3.board.hex`, also used by Skygraph). A BSP is
  identified as `<chip>@<firmware>`. `build-images.sh` writes
  `<chip>.bsp.json` next to each image and an ESP Web Tools manifest whose
  builds carry `wasm` and `bsp`. `.github/workflows/release.yml` builds the
  images on a tag `esp-base-v<version>`, attaches `.bin`, `.bsp.json` and
  `manifest.json` to the release, and mirrors every release to GitHub
  Pages (`firmware/<version>/`, `firmware/latest/`), because release assets
  are not readable cross-origin from a browser. Partial: the exporter and
  the manifest writer are checked locally; the workflow is linted
  (actionlint) but has not run yet.
- [ ] E14 A busy payload or an ESP-NOW flood cannot starve the serial
  links: the controller yields to the executor once per iteration of its
  running loop, and the radio task once per received frame. Before, an
  embassy task whose awaits were always ready never returned to the
  executor: `cam_jpeg_view`'s 1 ms decode timer has always fired again by
  the time a decode call returns (and a flood keeps the radio queue
  full), so the link task never sent the start reply nor read the
  host's retry, and `mwctl upload --start` stalled (150 s seen on the
  badge, the host blocked in `tcdrain`, see H2). A refused start is not
  affected: it allocates nothing beyond the image buffer, replies through
  a signal and returns to idle. Shell code; to be verified on hardware.
- [x] E15 While a payload runs, the controller accounts for its time and
  logs it every 5 s as two `sys/log` lines: wall time inside payload
  operations and its share, export calls, fuel and fuel per second while
  busy, the longest operation (µs and fuel), the split per operation kind
  (deliveries, `on_irq`, `tick`: calls / fuel / time), the time waiting
  for input, yielding and in its own work, and the radio task's time on
  received frames with their count. On by default
  (`esp_base::perf::ENABLED`); the accounting and the line format are a
  pure core, the clock reads and the logging shell code —
  `perf::tests::window_folds_operations_per_kind_and_tracks_the_largest`,
  `summary_splits_the_wall_time_and_rates_the_fuel`,
  `cost_is_the_difference_of_the_counters_and_saturates`, `due_after_one_interval`,
  `empty_window_reports_zeros_without_dividing_by_zero`,
  `log_lines_fit_a_sys_log_line`. The lines themselves are to be read on
  hardware (see "Interpreter speed on the badge").
- [x] E16 The boot log names the SPI flash mode and clock the bootloader
  set up (`flash: DIO 40 MHz (bootloader header)`), decoded from the image
  header at flash offset 0; code runs from flash through the instruction
  cache at that speed —
  `chip::tests::flash_settings_decode_the_image_header`.
- [x] E17 Requests reach `dispatch::handle_request` as a middleware
  `Request` with its `RequestMeta` (empty from a serial port; from ESP-NOW
  (O8) the sender's MAC as `SenderId`; no `sys/*` decision depends on it,
  the sender being unauthenticated — the over-the-air policy is
  `esp_base::ota`, O6), and
  `sys/info` ends with the node id from the chip's base MAC
  (`Context::node`; the ESP8266 build sends none) —
  `dispatch::tests::e17_info_ends_with_the_node_id_and_old_decoders_ignore_it`,
  `info_reports_device`.
- [x] E18 The radio receives `app/...` and `disc/...` keys
  (`radio::FILTERS`, the transport's two filter slots); `sys/...` never.
  A payload sends on `app/...` only: its publishes (`goes_over_air`, also
  checked again in the radio shell's `send`) and its source routes
  (`carries_routes`) refuse `disc/...`, which is reserved for the radio
  task's own beacon, so a payload cannot forge discovery beacons.
  Received beacons go to the directory, not to the payload. The only way
  `sys/...` crosses the radio is the separate request path of the
  over-the-air update (`MR` frames, built only by the radio task, admitted
  by `esp_base::ota`, O6/O16); a payload's publish is always an `MW`
  sample, even one whose payload is a whole `MR` frame, so it reaches
  neither discovery nor the request path —
  `radio::tests::e18_beacons_are_received_but_payloads_cannot_send_them`,
  `e18_o6_a_payload_reaches_neither_discovery_nor_the_request_path`,
  `r11_r12_only_app_keys_go_over_the_air`.
- [x] E19 While a camera source route runs, the radio task broadcasts a
  `disc/cam/jpeg` beacon (instance `cam-` + the MAC's last three bytes in
  hex, node id the MAC, endpoint local, TXT `key=<route key>`, TTL 30 s)
  at the route's start and every 15 s, and one goodbye when it stops:
  under 100 bytes per 15 s. Pure core `radio::disc` (`CamBeacon`,
  `cam_beacon`, the `discovery::beacon` codec); the shell sends it —
  `radio::disc::tests::e19_cam_beacon_names_kind_instance_node_and_route`,
  `e19_cam_beacon_runs_with_the_camera_route`;
  `route::sources::tests::r15_camera_routes_ask_for_a_capture_then_send_its_chunks`
  (`camera_key`). On hardware (ESP32-CAM) still to be seen.
- [x] E20 Every device keeps a `discovery::Directory` of 4 records fed
  from the `disc/...` beacons it receives (a missing node id is taken from
  the sample's sender) and logs on `sys/log`
  `disc: up <kind> <instance> node <16 hex> ttl <n> s (<k> known)`,
  `disc: updated ...`, `disc: down <kind> <instance> (goodbye, <k> known)`,
  and `disc: down <kind> <instance> (expired)` (refusals, E21, are not logged);
  refreshes are silent. The conagotchi badge runs this shell, so its log
  shows the ESP32-CAM's `disc: up cam/jpeg cam-...` line —
  `radio::disc::tests::e20_neighbours_log_up_refresh_down_and_expiry`,
  `e20_neighbours_fill_in_the_sender_and_ignore_non_beacons`. The line on
  the badge is to be read on hardware.
- [x] E21 Directory records are bound to the frame's sender (the ESP-NOW
  source MAC): the sender is the record's node and a beacon declaring a
  different node is refused; a record is updated or withdrawn only by the
  sender that created it; one sender holds at most `PER_SENDER` (2) of
  the 4 records, and a new record finding the directory full is refused,
  never evicting another's. Refusals are counted (`Neighbours::refused`),
  not logged. The source MAC is not authenticated, so this stops one node
  claiming another's identity or records, not a radio forging MACs —
  `radio::disc::tests::e21_records_are_bound_to_the_frame_sender`,
  `e21_one_sender_cannot_fill_the_directory`.
- [x] E23 The serial port tasks run their links with no inbox
  (`shell::link::INBOX` = 0): they read with `next_frame` and never wait
  in `request_with`/`serve_one`, so nothing could be queued, and each
  port saves 1 KiB of `.bss` (the ESP32-S3 main stack is what `.bss`
  leaves). With the default inbox the conagotchi badge's `.stack` fell
  to 40 920 B, under its 40 KiB check; with none it is 45 032 B —
  conagotchi `scripts/check.sh` "firmware main stack" step (2026-10-29),
  `firmware/build.sh esp32s3`.
- [x] E24 I2C bus 0 for payloads on the ESP32-S3 (ABI 3), the ESP32's
  driver and claims: SDA GPIO 5, SCL GPIO 6 (`chip::ESP32S3`'s `i2c0`, a
  board constant: no strapping, flash/PSRAM, USB or UART0 pin, free on the
  ESP32-S3-DevKitC-1 and on the conagotchi badge), clocks up to 400 kHz
  (bus 1 and faster clocks `Unsupported`); the pins are exclusive to the
  bus while open and released on stop. On both chips each byte has a
  software timeout of two byte times plus 100 µs (esp-hal's defaults left
  a stuck bus on the S3 unbounded), so a 64 + 64-byte transfer returns
  within about 37 ms at 100 kHz and 255 ms at 10 kHz. The ESP32-C3 and
  ESP8266 run no payloads, so they have no I2C or SPI —
  `chip::tests::e24_esp32s3_maps_i2c_bus_0_to_gpio_5_and_6`;
  `periph::claims::tests::e24_esp32s3_i2c_bus_0_holds_gpio_5_and_6_exclusively`;
  `periph::i2c::tests::e24_byte_timeout_is_two_byte_times_plus_slack`,
  `e24_a_full_transfer_is_bounded`, `e24_open_plan_accepts_bus_0_up_to_fast_mode`;
  `firmware/build.sh esp32s3`. Transfers on S3 hardware untested.
- [x] E22 The `disc:` log lines print radio-supplied kinds and instances
  with every byte outside printable ASCII, and `\`, as `\xNN`, so a
  beacon cannot inject terminal escapes or line breaks into `sys/log` —
  `radio::disc::tests::e22_log_lines_escape_radio_supplied_text`.
- [x] E25 Requests on keys the payload serves (ABI 5, M7) are routed by
  `esp_base::serve`, the pure core rp-base shares: `sys/...` always to the
  dispatcher and never servable (`Device::serve` refuses them
  `InvalidKey`), a key the running payload serves to `Payload::request`
  with a 512-byte reply (the serial bus's `MAX_REPLY`) and the request's
  meta (serial: no sender, no deadline), a trap answered `Internal` and
  the session ended, a stopped or trapped payload's keys `Unavailable`
  (the controller keeps the last run's keys, cleared when an upload
  changes the image), and other application keys `NotFound` as before;
  `node_id` is the base MAC zero-padded, the node `sys/info` reports, and
  `sys/info` sends `Caps::SERVE` on the builds with the runtime (ESP32,
  ESP32-S3; not the ESP32-C3 or ESP8266). Requests over ESP-NOW are not
  routed: over the air only the update keys are admitted (O6), and
  answering a payload's keys for unauthenticated radio peers would widen
  that policy, so they stay `NotOverAir` refusals. The conagotchi badge
  compiles this shell and gets the routing when it moves to this
  middleware —
  `serve::tests::m7_sys_keys_always_go_to_the_dispatcher_and_can_never_be_served`,
  `m7_served_keys_reach_a_running_payload_and_others_are_not_found`,
  `m7_a_stopped_trapped_or_loading_payload_is_unavailable_on_its_keys`,
  `m7_a_trap_answers_internal_and_stops_the_payload`,
  `m7_the_table_is_bounded_deduplicated_and_cleared_when_the_image_changes`;
  `dispatch::tests::info_reports_device`; chip clippy and
  `firmware/build.sh esp32`, `esp32s3`. The shell's routing
  (`shell/controller.rs`) is untested on hardware.
- [x] E27 The imperative shell is part of the `esp_base` library
  (`esp_base::shell`, feature `shell`, enabled by each chip feature), so
  a board crate depends on `esp-base` with a chip feature and calls
  `esp_base::shell::run(spawner, &BOARD)` instead of compiling the
  shell's sources by path. The `esp-base` binary is that call with the
  chip default. The firmware version and chip name in `sys/info` and the
  boot log are the caller's (`Board::firmware`, `Board::profile().name`),
  not the `CARGO_PKG_VERSION` of whichever crate compiles the shell. A
  board built from another chip's profile runs the chip default instead,
  reporting `<esp-base version>+wrong-board` and logging both chips. The
  binary crate keeps the entry point, the application descriptor and the
  `-Tlinkall.x` link argument. The pure core still forbids `unsafe`; with
  `shell` the crate denies it, keeping the one ADC pin `steal` the binary
  already allowed (`shell/adc.rs`). With 0.6's heap plan unchanged
  (`heap_main` 152 KiB) the ESP32-S3 `.stack` is 35 752 B (0.6 without
  the shell library and LED strips: 36 576 B) —
  `board::tests::e27_board_must_match_the_compiled_chip`;
  `firmware/build.sh esp32`, `esp32s3`, `esp32c3`; a scratch board crate
  depending on `esp-base` by path with `features = ["esp32s3"]` built
  with its own board (2026-11-17, with released 33–37, reserved 41 and safe-mode pin 21). On hardware still to be seen.
- [x] E28 A board profile (`esp_base::board::Board`) is constructible
  outside the crate with `const fn` builders on a chip profile (the 0.6
  `chip::Profile` on its board-pins map): the `sys/info` name (at most 32
  bytes), the firmware version, extra reserved pins, released pins (only
  those a chip reserves for module flash or PSRAM some boards lack,
  `Profile::is_releasable`: ESP32-S3 GPIO33–37, ESP32 GPIO16/17; never the
  console UART, USB D-/D+ or SPI flash pins), the presence button (default
  BOOT: GPIO0, or GPIO9 on the ESP32-C3), an optional safe-mode pin, the
  image cap (within one payload slot and, with the runtime, the heap
  plan) and fuel per call. Reserving and releasing change the pin map
  (`board_pins::PinMap::with_reserved`), so every pin check and
  `sys/board` (S8, answered from the board's profile) describe the board.
  `build` returns the first problem as a `BoardError`, so a bad `static`
  board is a compile error. `Board::chip_default` reproduces every chip's
  behaviour before boards existed. The shell builds its pin bank and ADC1
  from the board and never makes a `Flex` for, or enables the ADC on, a
  reserved pin —
  `board::tests::e28_chip_default_reproduces_every_chip_profile`,
  `e28_board_names_itself_and_reports_the_callers_firmware`,
  `e28_reserve_keeps_pins_from_payloads`,
  `e28_sys_board_describes_the_board_not_the_chip`,
  `e28_release_opens_module_psram_pins_only`,
  `e28_presence_and_safe_mode_must_be_payload_pins`,
  `e28_max_image_fits_a_slot_and_the_heap`,
  `e28_first_error_wins_and_errors_describe_themselves`;
  `chip::tests::e28_releasable_pins_are_reserved_module_memory_pins`;
  `board-pins` `tests::with_reserved_adds_and_removes_one_pin`;
  the `esp_base::board` doctest (a conagotchi-style board as a `static`).
- [x] E29 Safe mode: a board's optional safe-mode pin is sampled once at
  boot through the pin bank (pull-up enabled, 1 ms blocking settle,
  read, returned to high impedance), active low. Held, the stored
  payload stays installed and `Stopped` but is not autostarted, and
  `sys/log` says `safe mode: GPIO<n> held at boot; stored payload not
  started`; `sys/payload/start` still starts it. An unreadable pin is
  logged and does not block the start. Without `wasm` nothing autostarts,
  so the pin is not sampled. The decision is the pure
  `board::autostart` —
  `board::tests::e29_safe_mode_held_at_boot_skips_autostart_only`,
  `e29_safe_mode_keeps_the_payload_installed`. On hardware still to be
  seen.
- [x] E30 Fuel per call is a board field (`Board::fuel_per_call`,
  default `wasm_abi::FUEL_PER_CALL`, never zero); the controller meters
  every call into the payload with it —
  `board::tests::e30_fuel_per_call_is_a_board_field`,
  `e28_chip_default_reproduces_every_chip_profile`.

#### Interpreter speed on the badge

`cam_jpeg_view` decoded a 240×240 frame in 9 761 ms on the badge while an
ESP32-CAM flooded it with about 290 ESP-NOW frames a second: about 1.4 M
fuel per second, for 13.2 M fuel per frame measured in `payload-sim`.
Findings from the code and the built images, most likely cause first:

1. **Code runs from flash at espflash's defaults, DIO 40 MHz, and the
   radio evicts the interpreter from the instruction cache.** Neither the
   badge's runner nor `build-images.sh` passes `--flash-mode` or
   `--flash-freq`, and espflash 4 defaults the ESP32-S3 to DIO at 40 MHz:
   a 32-byte cache line costs about 150 SPI clocks, some 900 CPU cycles at
   240 MHz, where QIO at 80 MHz costs about a quarter of that. The
   interpreter's dispatch loop calls one of about 1 100 handlers per
   instruction, spread over 113 KB of flash; the i32, branch, copy and
   memory handlers alone are about 32 KB, the size of the whole
   instruction cache (already at its maximum: 32 KiB, 8 ways, 32-byte
   lines, esp-hal's default). Every received frame runs the Wi-Fi
   driver's receive path, much of it from flash, between interpreter
   instructions; refilling a 20 KB hot set at DIO 40 MHz takes about 2 ms.
   Placing the hot handlers in IRAM (esp-hal's `rwtext_hook.x`, enabled
   with `ESP_HAL_CONFIG_USE_RWTEXT_LD_HOOK`) is possible by section name,
   but IRAM comes out of the same SRAM as the main stack and the heap:
   the badge has about 7 KB above its 40 KiB stack floor, far from the
   32 KB the integer handlers need, without shrinking the payload heap.
2. **Deliveries of the flood.** Every received frame on a subscribed key
   is two export calls (`mw_alloc`, `on_message`) and a copy into linear
   memory, even when the payload then drops it; at 290 frames a second
   that is 580 calls a second on the main task between decode steps.
   The `perf:` lines' `msg` column measures it.
3. **Pacing (computed, small).** A frame is 1 start and 61 decode calls
   with a 1 ms one-shot gap between them, plus 105 panel transfers of at
   most 3 840 bytes at 40 MHz SPI (115 200 bytes, about 23 ms): about
   90 ms of a frame's wall time is gaps and transfers, under 1 % of
   9 761 ms.
4. **Build profile (ruled out).** The badge builds wasmi at
   `opt-level = "z"`, esp-base at `"s"`; at `3` the handlers come out
   the same size (the i32 add handlers byte for byte) and the image grows
   by 145 KB, so the interpreter's inner loop does not depend on it. No
   debug assertions or overflow checks in either release profile.
5. **Per-call host overhead (small).** Each export call looks the
   function up by name and refuels; next to a 200 000-fuel decode step
   this is noise, and for deliveries it is part of item 2.

The decisive measurements are the `bench` payload's rates with the radio
quiet and flooded, the `perf:` lines (fuel per second inside calls, and
where the rest of the time goes) and the same again after flashing with
`--flash-mode qio --flash-freq 80mhz` (`flash:` at boot shows which is in
effect).

### ESP8266 base firmware (`firmware-esp8266/`)

Protocol only: about 80 KB of DRAM cannot hold wasmi plus a 64 KiB page, so
like the C3 build it stores payloads but cannot run them. It is a blocking
super-loop on esp8266-hal (no executor on the LX106). esp8266-hal's runtime
crate `xtensa-lx-rt` 0.12 is vendored and patched for current rustc
(`#[unsafe(naked)]`, `naked_asm!`, one `global_asm!` block for the exception
handlers); the unsafe asm stays in that vendored dependency.

- [x] E7 Builds for `xtensa-esp8266-none-elf` from `firmware-esp8266/`,
  reusing the `esp_base` core unchanged apart from the chip profile —
  `firmware-esp8266/build.sh` release build (`#![deny(unsafe_code)]` in the
  binary, `#![forbid(unsafe_code)]` in its library); `firmware-esp8266/test.sh`
  clippy `-D warnings` for host and chip; `esp_base` changes limited to
  `chip::ESP8266` and `Profile::runtime`, covered by
  `chip::tests::profiles_match_chips`, `heapless_profiles_have_no_linear_memory`,
  `missing_pins_are_invalid`, `general_purpose_pins_are_allowed`,
  `max_image_fits_one_payload_slot`.
- [x] E8 Answers `sys/info`, installs payloads into flash at 0x100000 (above
  the 1 MB code window) with CRC-32 verification, keeps them across reboot,
  and refuses start. The 256 KiB region holds two 128 KiB slots (E12), so
  `sys/info` reports a capacity of 126976 bytes (124 KiB) and a rejected
  upload keeps the previous image —
  host: `controller::tests::fresh_boot_reports_empty_esp8266_without_runtime`, `upload_installs_and_survives_reboot`, `start_is_refused_and_stop_is_a_no_op`, `wrong_crc_commit_on_empty_flash_leaves_no_image`, `rejected_upload_keeps_previous_image`, `uploads_alternate_slots_and_newest_wins`, `corrupted_stored_image_boots_empty`, `largest_image_fits_a_slot`, `oversized_and_unknown_requests_are_refused`, `info_request_over_the_link`.
  Hardware (ESP8266EX, 4 MB flash, 2026-10-25, single-slot firmware before
  E12) with `mwctl`: `info` reported esp8266, `0.1.0+no-wasm`, ABI 2,
  capacity 258048; `upload echo.wasm` installed (status Stopped); after
  `mwctl reset` the boot log reported the stored image and `info` still said
  Stopped; `start` answered NotFound; `upload --corrupt-chunk 3` failed at
  commit with InvalidRequest and, with one slot, left status Empty. A
  252 KiB image also installed and survived reboot. The two-slot firmware
  was then verified on the board; see E13.
- [x] E9 The flash driver satisfies `NorFlash` semantics (4 KiB erase one
  sector per HAL call, 4-byte writes split at 256-byte pages, region-relative
  bounds) — `flash::tests::erased_reads_ff_and_writes_and_like_nor`, `addresses_are_region_relative`, `erase_issues_one_call_per_sector`, `writes_split_at_page_boundaries`, `aligned_page_sized_write_is_one_program`, `misaligned_requests_are_refused_without_device_access`, `out_of_region_requests_are_refused`, `whole_region_erases`, `device_failures_surface_as_other` (RAM model, `firmware-esp8266/src/flash/ram.rs`).
- [x] E10 `firmware/build-images.sh` emits `esp8266.bin` (merged, offset 0x0)
  and its manifest entry with `"wasm": false` —
  full four-chip `firmware/build-images.sh` run (2026-10-25) wrote
  `web/public/firmware/esp8266.bin` (78508 bytes, via
  `firmware-esp8266/image.sh`) and the `esp8266` manifest entry; the same
  merged image, written by `firmware-esp8266/flash.sh`, boots on the board.
- [x] E11 The hardware watchdog (26.8 s stage, fed every super-loop pass)
  resets the chip when starved, and the chip boots the firmware again —
  hardware (ESP8266EX, 2026-10-25), image built with the opt-in `wdt-test`
  feature (`firmware-esp8266/build.sh --features wdt-test`, then `flash.sh`),
  which runs normally for 5 s after boot, logs `wdt-test: starving watchdog`
  and stops feeding. A timestamped pyserial capture (DTR and RTS deasserted)
  over 130 s saw four resets, each with the ROM line `rst cause:4, boot
  mode:(3,7)` and `wdt reset`, followed by the `sys/log` banner
  `esp-base 0.1.0+no-wasm on esp8266`. Reset to reset took 31.865 to
  31.867 s, and the starve log to the next reset took 26.843 to 26.844 s,
  matching the 26.84 s stage. After a watchdog reset the PLL stays set up,
  so the ROM log arrives at 115200 baud, not the 74880 baud of a power-on
  boot. Rebuilt with plain `build.sh` (merged image byte-identical to the
  one built before the feature existed) and reflashed: `mwctl info`
  answered, and a 90 s capture saw no output and no reset.
- [x] E12 The payload store keeps two slots, so a failed upload keeps the
  previous image. The payload partition (ESP32 family) or region (ESP8266)
  is split into two equal slots, each a header sector (magic, length,
  CRC-32, generation) followed by the image; for 256 KiB that is 124 KiB
  per slot, which every chip's `max_image` fits. `begin` erases and fills
  only the inactive slot, and commit re-checks the written image's CRC
  before writing that slot's header, magic word last. Boot picks the valid
  slot (header decodes, image CRC matches) with the newer generation, by
  wrapping serial-number comparison, slot A on a tie; with neither valid
  the store is empty. The dispatcher returns to `Stopped`, not `Empty`,
  when a transfer or storage action fails while an image is installed —
  `store::tests::first_install_on_empty_flash_uses_slot_a`, `wrong_crc_commit_keeps_old_image_after_reboot`, `interrupted_transfer_keeps_previous_image`, `power_loss_at_any_flash_operation_keeps_old_or_new_image` (a torn erase or write injected at every flash operation in turn, with one, two or no prior images), `generations_alternate_slots_across_installs`, `generation_wraps_past_u32_max`, `corrupt_newest_slot_falls_back_to_older`, `both_slots_corrupt_boots_empty`, `limits_and_ordering_are_enforced`; `image::tests::region_splits_into_two_slots`, `generations_compare_across_wrap`, `newest_valid_slot_wins_and_ties_go_to_a`, `header_round_trips_and_rejects_erased_or_oversized`; `dispatch::tests::abandoned_transfer_keeps_installed_payload`, `failed_transfer_after_first_install_keeps_it`, `storage_failure_and_traps_update_status`; `chip::tests::max_image_fits_one_payload_slot` (RAM flash model).
- [x] E13 On the ESP8266 board, `mwctl upload ... --corrupt-chunk 3` after
  a good upload fails at commit and leaves the previous image installed
  (status Stopped, and still stored after `mwctl reset`), and `info`
  reports capacity 126976 — hardware (ESP8266EX, 2026-10-25), two-slot
  firmware (80004-byte merged image via `firmware-esp8266/flash.sh`):
  `info` reported capacity 126976 and status Empty; `upload echo.wasm`
  (5167 bytes) installed, status Stopped; `upload echo.wasm
  --corrupt-chunk 3` failed at step 13/13 with `sys/loader/commit`
  InvalidRequest and status returned to Stopped; after `mwctl reset` the
  boot log reported `stored payload: 5167 bytes, crc dd2098fa` and `info`
  said Stopped. A second good upload (into the other slot) then installed
  and survived `mwctl reset`, and a repeated corrupt upload again left
  status Stopped.

- [x] E26 Signed payloads on the ESP8266 (`esp-base` with `trust`): the
  trust record in the two sectors at `0x140000` (`flash::TRUST_OFFSET`,
  right after the payload region; the driver's window grows to
  `0x100000..0x142000`), `sys/trust/info|claim`, signed commits with
  Ed25519 or P-256 keys, `min_version` saved inside
  `PayloadStore::activate_with`, fail closed on an unreadable record; no
  re-key window (erase the two sectors with esptool) —
  `controller::tests::signed::e26_an_ed25519_claim_requires_signed_commits`,
  `e26_a_p256_claim_requires_signed_commits` (claim, unsigned / other key /
  tampered refused, signed installed, replay refused, the key and
  `min_version` across a reboot),
  `e26_the_trust_record_lives_after_the_payload_region`,
  `e26_an_unreadable_trust_record_refuses_installs_and_claims`; the release
  build (`build.sh`) and `test.sh` (clippy `-D warnings`). Not yet on the
  board.

### RP base firmware (`firmware-rp/`)

The base firmware for the Raspberry Pi Pico (RP2040) and Pico 2 (RP2350A,
Arm cores), one source tree with a cargo feature per chip, on embassy-rp.
It speaks the protocol of the ESP base firmware, unchanged, over the
chip's USB port as one CDC-ACM interface: COBS frames, the `sys/info`,
`sys/loader/*`, `sys/payload/*`, `sys/trust/*` and `sys/log` keys, signed
payloads, so `mwctl --port /dev/ttyACM0` and the web console work against
it as they do against esp-base.

Shared with esp-base rather than copied: the request decisions and storage
come from the `esp-base` library crate with its default features off and
`trust` on, the way the ESP8266 firmware uses it: `esp_base::dispatch`
(request table, loader state machine, payload lifecycle, trust rules),
`esp_base::store` and `esp_base::image` (the two-slot payload store),
`esp_base::trust_store` (the pinned key), `esp_base::start` (the heap
check) and `esp_base::periph::timers` (the payload timer table). None of
them changed, so esp-base's own gates are untouched. What esp-base keeps in
its private shell (U1's finding: the shell is not exported) is ESP-specific
and is written again for embassy-rp, kept thin: a one-port message bus, the
CDC link task and the controller loop (`firmware-rp/src/shell/`). The RP
pure core (`rp_base`, host tested) adds the flash maps, the chip profiles
and pin policy, the request service that performs the storage effects over
any NOR flash, the `sys/fw/*` seam and, on the RP2350, the A/B firmware
updater that serves it (`rp_base::ota`, see "A/B firmware OTA (RP2350)"),
the one-sector erase adapter and the untranslated-read window, the USB
framing rules and the heap budget.

Tasks: the USB device task, the link task (middleware's `SerialLink` over
the CDC halves joined as a `Duplex`), and the controller on the main task,
which owns the service (dispatcher state, payload store, trust record) and
the running payload. They meet only through the `'static` bus.

Middleware's transport traits on the device side of the link. Every
publication the device makes (log lines, payload status, payload
publishes, discovery beacons) leaves through the `SerialLink`'s
`Publisher`; the beacons are announced through middleware's `Announce`
trait (`discovery::beacon::PubSubDiscovery`) over the bus's `Uplink`, a
`Publisher` onto the link task's outbound queue. The link task reads with
`next_frame` rather than the link's `Subscriber` or `Responder`, because
requests and publications share the stream and each of those traits
waits for one frame kind and drops the other on a link without an inbox
(none here, to save its `.bss`, as esp-base's E23); requests on served
keys keep going through `rp_base::requests::handle` (V20), whose answer
also carries a stop, the service's notes and a start, which a
`transport::Handler` result cannot express. The wire protocol is
unchanged.

Discovery on the serial link (`rp_base::beacons`), so a Pico behind the
MCU gateway (RG8, RG9) is announced in the cluster: the device publishes
`disc/<kind>` beacons (format version 1) for at most 4 records, the
gateway's per-device cap. Its own record has kind `mw/node`, instance
`rp-` and the node id in lower-case hex, node the chip unique id (V1),
endpoint local and TXT `chip=` and `fw=`; while a payload runs, each key
it serves (ABI 5) is a record of that kind (a request to the kind
reaches the payload), same node and instance, no TXT, in slot order,
three at most beside the node record (the rest are logged once per run).
Every record has TTL 30 s and is sent again every 15 s; when a run ends
(stop, trap, `begin`, an activated commit) its keys get one goodbye each,
withdrawals going out before new announcements so the gateway's cap is
never exceeded; the node record is never withdrawn (an unplugged board
expires). The gateway refuses beacons until it has bound the device on a
`sys/info` reply, so answering `sys/info` sends every record again, at
most every 5 s, behind the response. A payload cannot publish on
`disc/...` (nor `sys/...`), as on esp-base (E18), since the gateway
announces every beacon on the link as the device's.

Flash maps (offsets from the start of flash; every region whole 4 KiB
sectors, checked by `layout::FlashMap::check`):

| board | partition table | firmware | firmware slot B | update record | payload store | trust | unused |
|---|---|---|---|---|---|---|---|
| Pico, RP2040, 2 MiB | — | 0x000000, 1.5 MiB (boot2, then the image) | — | — | 0x180000, 256 KiB | 0x1C0000, 8 KiB | 248 KiB |
| Pico 2, RP2350, 4 MiB | 0x000000, 8 KiB | 0x002000, 1528 KiB (slot A, partition 0) | 0x180000, 1528 KiB (partition 1, linked to A) | 0x2FE000, 8 KiB | 0x300000, 256 KiB | 0x340000, 8 KiB | 760 KiB |

The payload store is the ESP partition's size, so both report the same
124 KiB slot capacity (capped by the chip's `max_image`). The RP2350's
payload store and trust record kept their offsets when the A/B layout
came, so a board flashed before keeps its payload and its pinned key. The
RP2350 image is linked at 0x10000000 for one slot (`memory-rp2350.x`
`FLASH` = 1528 KiB); the boot ROM maps the slot it boots there through
the QMI's address translation (window 0), so the same image runs from
either slot.

Under that translation 0x10000000 is the running slot, and anything past
its end faults, while the boot ROM's erase and program functions (which
embassy-rp's flash driver calls) take physical offsets. So the shell maps
the whole flash, untranslated, at XIP window 1 (0x10400000, QMI
`ATRANS1` base 0, 4 MiB; a safe PAC register write) and every flash access
of the store, the trust record and the updater goes through
`rp_base::flash::Window`, which reads at 4 MiB + offset (the driver is
declared 8 MiB for that) and erases and writes at the offset: every offset
in the table above is physical for reads, erases and writes alike. On a
board without a partition table nothing is translated and the window is
the identity, so the same build works there (without the updater).

RAM: the RP2040 build has no heap (no runtime) and 27 KB of static RAM
(the beacon announcer's 2.6 KiB included, V21), leaving about 237 KiB of
stack. The RP2350 build holds a 384 KiB heap arena
in `.bss` (static RAM 436 KB in all, the firmware updater's 5 KiB sector
stash, the 4 KiB SPI transfer buffer, the 512-byte reply a served request
may need (V20), the beacon announcer and the main task's larger future
included; the controller is no longer stored twice in that future),
leaving about 94 KiB
for the main stack, above the 31 KiB a payload load needs on the ESP32-S3. Payloads get
128 KiB of linear memory and images up to 64 KiB; on 32 bits the heap
bound of a 64 KiB image at the full memory cap is 344 KiB (296 KiB while
compiling), so every image the store accepts is admitted. The byte-page
builds of `blink` (1 992 B) and `echo` (2 700 B, 16 KiB memory,
`payloads/scripts/build-byte-pages.sh`) are bounded at 63 and 65 KB (67
and 69 KB with the margin); their 64 KiB-page builds, charged at the
128 KiB cap, at 178 and 180 KB. The byte-page builds would also fit the
RP2040's RAM; what keeps payloads off it is the missing atomics, not
memory.

Payload ABI on the RP2350 (the RP2040 runs no payloads):

| ABI call | RP base |
|---|---|
| `log`, `publish`, `subscribe`, `set_tick`, `now_ms`, `now_us` | yes; `publish` on `sys/...` or `disc/...` is `InvalidKey` (V24) |
| `gpio_output`, `gpio_input`, `gpio_write`, `gpio_read` | yes: GPIO 0–22 and 25 (LED); 24 (VBUS sense) input only; 23 and 29 reserved; `Busy` on a pin an SPI or I2C bus holds |
| `timer_start`, `timer_stop`, `irq_overflow` | yes: four software timers fired by the controller loop, delivered to `on_irq` |
| `adc_read` | yes: GPIO 26–28 (ADC0–ADC2), 12-bit; those pins are analog only |
| `spi_open`, `spi_transfer`, `dma_read` (`Spi0`) | yes: bus 0 on SPI0 or SPI1, whichever the payload's pins select (pins checked against the GPIO function table); 1.93 kHz (RP2040) / 2.31 kHz (RP2350) to 40 MHz, never faster than asked; modes 0–3; CS any output pin, low for the whole transfer; up to 4092 bytes pumped through the FIFOs by the controller loop (no DMA), completion as `DmaDone` |
| `i2c_open`, `i2c_transfer` | yes: bus 0 SDA GPIO 4 / SCL GPIO 5, bus 1 SDA GPIO 6 / SCL GPIO 7 (internal pull-ups on), 10 kHz–1 MHz; blocking, each transfer time bounded; NACK, arbitration loss and timeout are `Transport`; address-only probes `Unsupported` |
| `gpio_irq` | `Unsupported` |
| `uart_open`, `uart_write`, `uart_read`, `dma_read` (`Uart1Tx`) | `Unsupported` |
| `pwm_open`, `pwm_set`, `pwm_stop` | `Unsupported` (no pins bound to PWM on this board map) |
| `route_source`, `route_sink`, `route_stop`, `route_stat` | `Unsupported` |
| `serve`, `node_id` (ABI 5) | yes: any non-`sys` key; serial requests on served keys reach `on_request` (`rp_base::requests`, V20); `node_id` is the chip unique id `sys/info` reports |

SPI and I2C on the RP base. Both chips route each peripheral signal to
fixed GPIOs (functions F1 and F3 of the datasheets' GPIO function tables,
identical for GPIO 0–29 on the RP2040 and RP2350): SPI0 has SCK on 2, 6,
18, 22, TX (MOSI) on 3, 7, 19, 23 and RX (MISO) on 0, 4, 16, 20; SPI1 SCK
on 10, 14, 26, TX on 11, 15, 27, RX on 8, 12, 24, 28; I2C0 SDA on every
pin `n` with `n % 4 == 0`, I2C1 SDA on `n % 4 == 2`, SCL one above. The
ABI has one SPI bus, so bus 0 lands on whichever controller its pins name;
the board maps I2C bus 0 and 1 to the Pico pinout's defaults (GP4/GP5,
GP6/GP7). The controllers are driven through embassy-rp's PAC, not its
drivers: those take pins by type, which the pin bank (one `Flex` per
payload pin for the firmware's life) cannot give, and their blocking loops
are unbounded on a stuck bus. A bus takes a pin by switching its function
select and gives it back as an input without pull. Pins are exclusive both
ways (`rp_base::periph::claims`): a bus cannot take a pin another bus holds
or one the payload configured as GPIO, and `gpio_*` on a bus pin is
`Busy`; reserved and ADC pins are `Unsupported` for every bus. (esp-base
answers a pin held by another peripheral with `InvalidArgument` and lets a
peripheral take a GPIO pin.) An I2C transfer gives up after twice its bus
time plus 2 ms (at most 237 ms) and an SPI transfer after twice its bus
time plus 100 ms; a fault resets the controller. A stop, trap or upload
holds every controller in reset and frees every pin.

Known gaps: neither board has a presence button wired, so there is no
re-key window (a claimed device is re-keyed by erasing the trust region,
for example `picotool erase` of its two sectors); the RP2040 stores
payloads but cannot run them until wasmi supports targets without CAS
atomics; the device announces but does not browse (beacons from the host
reach a subscribed payload like any publication); nothing has run on
silicon yet, so neither has a Pico behind the gateway (V25).

- [x] V1 `sys/info` reports the chip (`rp2040`, `rp2350`), the firmware
  version (`+no-wasm` on the RP2040), the store capacity and, as node id,
  the chip's 64-bit unique id (the flash unique id on the RP2040, the OTP
  chip id on the RP2350), which is also the USB serial number in hex —
  `service::tests::v1_info_reports_the_rp_chip_capacity_and_node_id`,
  `node::tests::v1_node_id_and_usb_serial_come_from_the_unique_id`.
- [x] V2 The flash maps above are sector aligned, inside the flash, free of
  overlaps, start at offset 0 (the firmware, or on the RP2350 the
  partition table), hold the 8 KiB trust record and a 256 KiB payload store
  (124 KiB slots); the RP2350 has two equal firmware slots, the partition
  table and the two-sector update record outside both slots, and only all
  three together; the `FLASH` length of `memory-rp2040.x` and
  `memory-rp2350.x` equals the map's linked firmware size —
  `layout::tests::v2_both_maps_are_valid_and_keep_the_esp_payload_capacity`,
  `y13_rp2350_has_a_table_two_equal_slots_and_the_record_outside_them`,
  `v2_memory_x_flash_lengths_match_the_maps`, `v2_check_refuses_broken_maps`.
- [x] V3 Payloads go into the two-slot store with esp-base's semantics: an
  upload survives a reboot and starts; a serial `begin` stops a running
  payload; a commit with a wrong CRC, or a transfer cut by power loss,
  keeps the previous image; an image larger than a slot is refused —
  `service::tests::v3_an_upload_survives_a_reboot_and_runs_on_start`,
  `v3_a_cut_or_spoiled_transfer_keeps_the_previous_image`,
  `v3_an_image_larger_than_a_slot_is_refused` (RAM flash model with
  power-loss injection).
- [x] V4 Signed payloads: an unclaimed device accepts any commit; a claim
  pins the key and survives reboots; once claimed, unsigned, foreign-key
  and replayed commits are denied with the previous image kept; a signed
  commit raises `min_version`, which reaches flash before the new slot
  header (a power cut in between keeps the old image with the raised
  `min_version`, and RAM adopts it); a second claim is denied —
  `service::tests::v4_a_pinned_key_and_its_min_version_survive_reboots`,
  `v4_min_version_reaches_flash_before_the_new_header`.
- [x] V5 Flash erases are issued one 4 KiB sector per driver call, so
  interrupts (USB) are serviced between sectors; on the RP2350 reads go
  through the untranslated window and every access is bounded by the
  physical flash — `flash::tests::v5_erases_one_sector_per_driver_call`,
  `y12_window_reads_through_the_untranslated_alias_and_writes_physically`.
- [x] V6 `sys/fw/*` belongs to the firmware-update backend, a generic
  `FwUpdate<F>` parameter of the service that gets the flash (lent by the
  payload store), the node id, the root of trust and the self-test with
  each request: the RP2350 build's backend is the A/B updater (Y12); the
  `Unsupported` stub answers `Unavailable`; without `fw-update` (RP2040)
  the keys are `NotFound`; none touches the payload loader, store or
  status — `fw_update::tests::v6_the_reserved_keys_are_under_the_prefix`,
  `service::tests::v6_sys_fw_keys_go_to_the_update_backend_only`,
  `ota::tests::y12_requests_reach_the_updater_and_unknown_fw_keys_are_not_found`.
- [x] V7 Heap plan: the RP2040 has no heap; the RP2350's 384 KiB arena
  holds linear memory, the largest image and the interpreter reserve and
  leaves at least 128 KiB of SRAM for statics and stack; its heap check
  admits images up to the 64 KiB cap at either 16 KiB (byte pages) or
  128 KiB of memory (on the 64-bit host bound, which is larger, at least
  40 KiB), and a smaller heap admits less —
  `chip::tests::v7_heap_plans_fit_and_images_fit_a_slot`,
  `budget::tests::v7_the_rp2350_heap_admits_images_up_to_its_cap`,
  `v7_a_smaller_heap_admits_less`.
- [x] V8 Pins follow the Pico board map: pins the chip lacks are
  `InvalidArgument`, 23 and 26–29 `Unsupported` as GPIO, 24 input only;
  `adc_read` maps GPIO 26–28 to ADC0–ADC2; GPIO modes follow esp-base's
  rules (write needs an output, read of an unconfigured pin is
  `InvalidArgument`) and every configured pin is listed for release —
  `chip::tests::v8_pins_follow_the_pico_board_map`,
  `v8_adc_reads_gpio_26_to_28`, `pins::tests::v8_gpio_modes_follow_the_esp_base_rules`.
- [x] V9 `mwctl`, unchanged, drives the service over a byte stream:
  `info`, `upload --start`, `stop`, `trust claim`, signed and refused
  uploads, with the image on flash after a reboot —
  `service::wire::v9_mwctl_info_upload_and_start_work_unchanged`,
  `v9_mwctl_signed_upload_and_trust_work_unchanged` (mwctl's `Device` over
  an in-process transport into the real service).
- [x] V10 USB CDC framing: a flushed write whose last packet was a full 64
  bytes is ended with a zero-length packet; after a send times out
  (nobody reading the port) publications are dropped until a frame
  arrives — `usb::tests::v10_a_frame_ending_on_a_full_packet_gets_a_zero_length_packet`,
  `v10_publications_are_dropped_while_the_host_is_away`.
- [x] V11 The RP2040 build stores payloads but refuses `sys/payload/start`
  (`NotFound`), and `mwctl` sees it as a `+no-wasm` device —
  `service::tests::v11_without_the_runtime_payloads_are_stored_but_not_started`,
  `service::wire::v11_mwctl_sees_a_no_wasm_rp2040`.
- [x] V13 The service fails closed when the trust record cannot be read
  at boot (either sector unreadable, or the region unusable): payload
  `begin`, `chunk`, `commit` (signed or not) and `sys/trust/claim` answer
  `Unavailable` and change nothing, instead of being decided as on an
  unclaimed device (esp-base's `TrustStore::open` reads an unreadable
  sector as holding no record, so the service probes both sectors first);
  `sys/info`, `sys/trust/info`, start and stop still answer; the self-test
  fails —
  `service::tests::v13_an_unreadable_trust_record_refuses_payload_installs_and_claims`;
  `ota::tests::y16_an_unreadable_trust_record_refuses_firmware_installs`
  (loader part).
- [x] V14 The `periph_demo` payload (one SPI loopback transfer and one
  register read from a configured I2C address, no address scanning) runs
  in `payload-sim` against its SPI loopback and I2C register device, and
  its byte-page build (16 KiB memory) fits the Pico 2 heap —
  `tools/payload-sim/tests/periph_demo.rs`
  (`v14_periph_demo_runs_spi_loopback_and_i2c_read_in_the_simulator`,
  `v14_periph_demo_logs_a_mismatch_when_miso_disagrees`; 4 922-byte image);
  `budget::tests::v7_the_rp2350_heap_admits_images_up_to_its_cap`
  (byte-page images up to the 64 KiB cap at 16 KiB memory).
- [x] V15 SPI pins follow the chips' GPIO function tables: SCK, MOSI and
  MISO must carry their signal and sit on one controller (SPI0 or SPI1);
  CS may be any output pin; a pin without the signal or signals on two
  controllers are `Unsupported`, the board policy applying first, for the
  RP2040 and the RP2350 alike —
  `periph::func::tests::v15_function_tables_match_the_datasheets`,
  `v15_spi_pins_resolve_onto_one_block_on_both_chips`.
- [x] V16 I2C buses 0 and 1 use GPIO 4/5 and 6/7, which carry I2C0 and
  I2C1 in the function table; every ABI clock (10 kHz–1 MHz) has a timing
  within 1 % at 125 and 150 MHz `clk_peri`, others are refused; a transfer
  is the writes, a repeated start and the reads with one stop at the end;
  address-only probes are `Unsupported`; every transfer has a time bound
  (at most 237 ms); NACK, arbitration loss, other aborts and the timeout
  are `Transport` —
  `chip::tests::v16_i2c_buses_map_to_the_pico_default_pins`;
  `periph::i2c::tests::v16_every_abi_clock_has_a_timing_on_both_chips`,
  `v16_clocks_outside_the_abi_or_the_divider_are_refused`,
  `v16_transfers_are_writes_then_reads_after_a_repeated_start`,
  `v16_every_transfer_is_bounded_in_time`, `v16_every_fault_is_transport`.
- [x] V17 The SPI divider gives the fastest clock not above the request
  (requests below the slowest divider are `Unsupported`), modes map to
  polarity and phase, the FIFO pump moves every byte in bounded steps
  with never more than 8 bytes in flight and receives in place, and every
  transfer has a time bound —
  `periph::spi::tests::v17_the_divider_never_exceeds_the_request_and_is_the_closest`,
  `v17_clocks_below_the_slowest_divider_are_unsupported`,
  `v17_modes_map_to_polarity_and_phase`,
  `v17_the_pump_moves_every_byte_in_bounded_steps`,
  `v17_every_transfer_is_bounded_in_time`.
- [x] V18 Bus pins are exclusive: the SPI bus and each I2C bus hold their
  pins, `gpio_*` on them is `Busy`, a bus cannot take another bus's pin or
  a payload GPIO pin (`Busy`), reserved and ADC pins never become bus pins,
  re-opening SPI replaces its pins and release frees one owner —
  `periph::claims::tests::v18_buses_hold_their_pins_and_gpio_is_busy_on_them`,
  `v18_pins_are_exclusive_between_buses_and_gpio`,
  `v18_reopening_spi_replaces_its_pins_and_release_frees_one_owner`,
  `v18_analog_and_reserved_pins_never_become_bus_pins`. The shell's
  release on stop (controllers in reset, pins back to inputs) is in
  `shell/device.rs` and untested on hardware.
- [ ] V19 On a Pico 2, `periph_demo` with GP19 jumpered to GP16 logs
  `spi loopback ok` every period, and with an I2C target on GP4/GP5 at the
  configured address logs the register's value; a missing target logs
  `Transport`; after `mwctl stop` GP4/5 and GP16–19 are GPIO inputs again.
  Not yet run on hardware.
- [x] V20 Requests on served keys (ABI 5, M7) go through
  `rp_base::requests::handle` over any `wasm_host::Device`, the routing of
  `esp_base::serve` (E25): `sys/...` and unserved keys to the service, a
  served key of the running payload to `Payload::request` with a 512-byte
  reply (the bus's `MAX_REPLY`, up from 128) and the link's meta (its peer
  as sender, if it has one; serial frames carry no deadline), a trap
  answered `Internal` with the payload marked trapped and stopped, the
  keys of a stopped or trapped payload `Unavailable` until the next run or
  an upload, and `sys/info` with `Caps::SERVE` on the RP2350 (none on the
  RP2040, which runs no payloads); `RpDevice::node_id` is the chip unique
  id. The round 8 `pico-led` phase server
  (`tools/payload-sim/tests/fixtures/phase/`), installed through the
  loader and started, runs over serial frames (requests in as
  `Frame::Request`, replies out as `Frame::Response`, its reports out as
  `[pub]` frames decoded with `recipe_core::wire`): Start(250 ms, 3) is
  accepted Running, a second Start rejected Running, an out-of-range one
  `InvalidRequest`, three toggles later Complete, Reset to Idle with the
  LED off; after `stop` the key is `Unavailable`, after a new upload
  `NotFound` —
  `requests::tests::m7_the_pico_led_phase_server_runs_blink_to_complete_through_the_request_service`,
  `m7_a_trap_answers_internal_stops_the_payload_and_its_key_is_then_unavailable`,
  `m7_without_the_runtime_sys_info_reports_no_capability`; clippy rp2350
  and rp2040, `firmware-rp/build.sh rp2350`. The controller's use of it
  (`shell/controller.rs`) is untested on hardware.
- [x] V21 The device's discovery records: its own, kind `mw/node`,
  instance `rp-<node id in hex>`, node the chip unique id, endpoint local,
  TTL 30 s, TXT `chip=` and `fw=` (an entry that does not fit is left
  out), a version 1 beacon on `disc/mw/node` under 70 bytes; then one per
  key the running payload serves, of that kind, in slot order, at most 4
  records in all (the gateway's `MAX_DEVICE_SERVICES`); repeats, `disc/`
  keys, keys over `MAX_KIND_LEN` and keys beyond the cap are left out and
  counted, at most `MAX_SERVES` keys looked at; the device never browses —
  `beacons::tests::v21_the_node_record_names_the_chip_unique_id_chip_and_firmware`,
  `v21_served_keys_are_announced_as_kinds_beside_the_node_record_up_to_the_cap`,
  `v21_the_device_never_browses`.
- [x] V22 The announcer (`PubSubDiscovery` over a `Publisher`) keeps the
  records in step: an unchanged record is not sent again, a new or changed
  one is announced, one no longer wanted is withdrawn with a goodbye
  before anything new is announced; each record is sent again every half
  TTL (15 s); when a run ends the served keys get their goodbyes and the
  node record stays. Over a real `SerialLink` whose bytes are decoded as
  publish frames on `disc/<kind>` and folded into a directory under the
  gateway's E21 rules, every record names the device's node (goodbyes
  none), the device never holds more than 4 and none is refused, even when
  a payload serving three keys is swapped for one serving three others;
  with the real interpreter, the `pico-led` phase server's key is
  announced while it runs and withdrawn after `stop` and after an upload,
  and announced again on restart —
  `beacons::tests::v22_plan_withdraws_what_is_not_wanted_and_leaves_unchanged_records_alone`,
  `v22_the_announcer_on_the_serial_link_refreshes_and_says_goodbye_when_the_run_ends`;
  `requests::tests::v22_the_pico_led_phase_key_is_announced_while_it_runs_and_withdrawn_when_the_run_ends`.
  The controller's use of it (`shell/controller.rs`: each session pass,
  the refresh wake-up) is untested on hardware.
- [x] V23 Answering `sys/info` (the gateway's bind, RG9) sends every
  wanted record again, behind the response, at most once per 5 s; within
  that only what changed is sent, and a resend restarts the record's
  refresh interval —
  `beacons::tests::v23_answering_sys_info_resends_every_record_at_most_every_five_seconds`.
- [x] V24 A payload cannot publish on `disc/...` or `sys/...` (E18 on the
  serial link: the gateway announces every beacon on the link as the
  device's), and a served `disc/` key is never announced; other keys, such
  as `discovery/x`, are unaffected —
  `beacons::tests::v24_a_payload_cannot_publish_beacons_or_system_keys`.
  The device shell's use of it (`RpDevice::publish`) is in
  `shell/device.rs`.
- [ ] V25 A Pico 2 running `pico-led`, attached to `mw-gateway`, shows up in
  a cluster session's `ZenohDiscovery` browse as `mw/node` and as its
  phase key with node = its chip unique id, and the phase key goes `Down`
  after `mwctl stop`. Not yet run on hardware.
- [ ] V12 On a Pico and a Pico 2 flashed with the UF2 images (the Pico 2
  with its factory UF2), the CDC port enumerates, `mwctl info` reports the
  chip and node id, an upload survives a power cycle, and on the Pico 2
  `blink` toggles GPIO 8 and publishes `app/blink/state`. Not yet run on
  hardware.

### Linux payload host (`posix-node/`, PN…)

`mw-posix-node` (crate `posix-node/`, package and binary `mw-posix-node`;
`mw-pi-node` until it hosted more than Pis) makes a Linux host, a
Raspberry Pi Zero 2 W or Pi 3 on a 64-bit OS in the first place and the
Kria KD240 after it, a base firmware in a process: it runs WASM payloads itself,
accepts the same signed payload updates as the microcontroller base
firmwares, and joins the cluster through the same gateway. On the wire it
is a board: COBS frames, `sys/info`, `sys/loader/*`, `sys/payload/*`,
`sys/trust/*` and `sys/log` as esp-base and rp-base serve them, so
`mwctl` and the web console speak to it unchanged.

Shared rather than copied, as rp-base does it: esp-base with its default
features off and `trust` on gives the request table, the loader state
machine, the payload lifecycle and the trust rules (`esp_base::dispatch`),
the two-slot payload store (`esp_base::store`, `esp_base::image`), the
pinned key (`esp_base::trust_store`), served-key routing
(`esp_base::serve`) and the payload timer table
(`esp_base::periph::timers`); payloads run in `wasm-host`. None of them
changed. Two manifest changes make the sharing possible: esp-base
declares `rust-version` 1.91, what its library needs (the chip builds
still need 1.95, which esp-hal 1.2 declares and cargo enforces), so the
root workspace's default toolchain builds it; and the root manifest no
longer lists `"."` among its members (the root package is a member
anyway), because that entry made every path under the root an explicit
member and defeated `exclude` for the path dependency on `firmware/`.

What the crate adds, each part a pure core or a thin shell:

* the configuration (`config`, `MW_POSIX_NODE_STATE`, `MW_POSIX_NODE_NODE_ID`,
  `MW_POSIX_NODE_MACHINE_ID`, `MW_POSIX_NODE_MEMORY_BYTES`,
  `MW_POSIX_NODE_LOCAL_SERIAL`; the in-process gateway reads its own
  `MW_GATEWAY_*`, of which `MW_GATEWAY_SERIAL` and `MW_GATEWAY_BAUD` go
  unused, and the runner its `MW_*`, `MW_ZENOH_ROUTER` required);
* the node id (`node_id`): `MW_POSIX_NODE_NODE_ID` when set, otherwise the
  first 8 bytes of SHA-256 over a domain string and the systemd machine
  id, which is stable across reboots and stays off the wire; without
  either the node does not start;
* the flash (`flash`, `layout`): a NOR flash model with the ESP and RP
  drivers' rules whose sectors persist as files under
  `<state>/flash/`, payload store 512 KiB (two 256 KiB slots, 252 KiB
  images) and trust record 8 KiB;
* the request service (`service`), rp-base's over that flash with no
  firmware updater: `sys/fw/*` is `NotFound`, as on the RP2040, and the
  binary is updated by the host's package manager;
* the payload device (`device`) and the controller (`controller`), one
  synchronous state machine for the service and the running payload;
* the shell (`shell`): the device thread over its serial links and the
  gateway on the other end of a `gateway::io::ChannelIo` pair, inside the
  one process.

Payload ABI on the node:

| ABI call | mw-posix-node |
|---|---|
| `log`, `publish`, `subscribe`, `set_tick`, `now_ms`, `now_us` | yes: publications and `sys/log` lines to every link, the gateway relaying `app/**` to Zenoh; a monotonic clock from the node's start |
| `timer_start`, `timer_stop`, `irq_overflow` | yes: four software timers fired by the controller, delivered to `on_irq` |
| `serve`, `node_id` (ABI 5) | yes: any non-`sys` key; requests on served keys reach `on_request` with a 512-byte reply; `node_id` is the node id `sys/info` reports |
| `gpio_*`, `gpio_irq`, `adc_read`, `spi_*`, `dma_read`, `i2c_*`, `uart_*`, `pwm_*`, `route_*` | `Unsupported` |

Storage and power loss. Each sector is one file, replaced atomically
(written to a temporary file, `fsync`ed, renamed over the sector's file,
the directory `fsync`ed); an erased sector is a missing file, so a fresh
state directory reads as blank flash. Writes go to the memory image and
mark their sector dirty; the dirty sector is stored before any other
sector is touched and whenever the service syncs, which it does after
every storage action but a chunk write. At most one sector is ever ahead
of the disk, so after a crash the disk holds the image after a prefix of
the operations, the model esp-base's store and trust record are proven
against, and no sector is ever torn; a reply confirming an activation or
a claim is sent only once it is on disk. A failed store poisons the flash
(every later operation fails, so requests answer `Internal`) until a
restart re-reads the disk. The state directory is locked while the node
runs. With no presence button there is no re-key window: a claimed node
is re-keyed by stopping it and deleting the trust sectors
(`flash/sector-0128`, `flash/sector-0129`).

The process. The device thread runs a current-thread tokio runtime, so a
payload call (fuel bounded) never holds up the gateway's tasks, and owns
the controller and one `SerialLink` per link: the gateway's, and
optionally a local one (`MW_POSIX_NODE_LOCAL_SERIAL`: a USB gadget's
`/dev/ttyGS0` or one end of a PTY pair, opened with the gateway's
`io::open_serial`, for `mwctl`). Requests are answered on the link they
came from; publications, log lines and status changes go to all. The
gateway (`mw_gateway::start_with_store`, as `mw-gateway`'s own binary
starts it) binds to the node id from `sys/info`, relays `app/**` to Zenoh
and serves `gw/sys`; the binary runs `mw_gateway::service` (named
`mw/gateway`, the gateway's fixed service name) under the runner until
SIGTERM or SIGINT, then stops the payload, syncs the flash and withdraws
what the gateway announced. Updates through the cluster go through the
gateway's update gate (RG20–RG27), never through `MW_GATEWAY_SYS_ALLOW`:
the caller must be an updater (`MW_GATEWAY_UPDATERS`), the node claimed,
commits signed, start and stop signed control requests over the node id's
first six bytes with a counter above the gateway's floor, and every
mutating request must carry an `x-request-id`; `sys/trust/claim` never
passes, so a node is claimed over its local link (physical access, like
a board's USB cable). The floor is computed and persisted as in
`mw-gateway` (`state::floor_at_start`, `ControlStore`); when
`MW_GATEWAY_STATE` is unset the store lives in `<MW_POSIX_NODE_STATE>/gateway`,
so one directory holds all of the node's state. `mw-update` drives the
node as it drives any board behind a gateway. The cluster cannot reach a
payload's served
`app/...` keys through the gateway at all; the local link can. Tests
marked *(mw-posix-node)* run under `cargo test -p mw-posix-node` and
`cargo test --workspace`; none opens a serial port or a GPIO chip, and
network tests use 127.0.0.1 only.

- [x] PN1 `PosixNodeConfig::from_env` parses `MW_POSIX_NODE_STATE` (default
  `/var/lib/mw-posix-node`), `MW_POSIX_NODE_NODE_ID` (16 hex digits, not all
  zeros, winning over the machine id), `MW_POSIX_NODE_MACHINE_ID` (default
  `/etc/machine-id`), `MW_POSIX_NODE_MEMORY_BYTES` (64 KiB to 64 MiB, default
  1 MiB) and `MW_POSIX_NODE_LOCAL_SERIAL`; empty is unset and a malformed
  value names its variable —
  `config::tests::pn1_defaults`, `pn1_parses_every_variable`,
  `pn1_malformed_values_name_the_variable` *(mw-posix-node)*.
- [x] PN2 The node id is the configured one or the first 8 bytes of
  SHA-256 over `mw-posix-node/node-id/v1\0` and the machine id (32 hex
  digits, case folded, blanks trimmed): the same machine gives the same
  id, another machine another, malformed ids and an all-zero id are
  refused —
  `node_id::tests::pn2_machine_id_hashes_to_a_stable_node_id`,
  `pn2_a_configured_node_id_wins_and_is_checked` *(mw-posix-node)*.
- [x] PN3 The flash model follows the NOR rules (4-byte aligned reads and
  writes inside the device, writes only clear bits, 4 KiB erases to
  `0xFF`, a blank device reads erased); one dirty sector is stored before
  another is written or erased and on sync; a failed store poisons the
  flash; and power loss at every store of a claim followed by a signed
  upload leaves, after a restart, the old or the new image and the old or
  the new trust record, the new image never with the old `min_version`,
  and nothing a reply confirmed lost —
  `flash::nor::tests::pn3_spans_are_aligned_and_bounded`,
  `pn3_writes_only_clear_bits_and_split_by_sector`;
  `flash::tests::pn3_blank_flash_reads_erased_and_writes_follow_nor_rules`,
  `pn3_one_dirty_sector_is_stored_before_another_is_touched_and_on_sync`,
  `pn3_a_failed_store_poisons_the_flash`;
  `service::tests::pn3_power_loss_at_any_store_leaves_the_old_or_the_new_image_and_record`
  *(mw-posix-node)*.
- [x] PN4 Sectors persist under `<state>/flash/` as whole 4096-byte files
  named `sector-NNNN`; an erased sector is a missing file; a leftover
  temporary file (a crash before the rename) leaves the old sector and is
  removed at open; a sector file of another length is refused, naming it;
  a second process cannot open a locked state directory —
  `flash::dir::tests::pn4_file_names_are_canonical`,
  `pn4_sectors_persist_as_whole_files_and_erased_is_missing`,
  `pn4_one_process_holds_the_state_directory`; `posix-node/tests/node.rs`:
  `pn4_the_state_directory_is_held_by_one_node` *(mw-posix-node)*.
- [x] PN5 The service answers like a board: `sys/info` names the chip
  `linux-<arch>` (`linux-aarch64` on the Pi), the version, the node id,
  `Caps::SERVE`, ABI 5 and a 252 KiB capacity; every `sys/fw/*` key is
  `NotFound`; the trust rules are esp-base's (unclaimed accepts unsigned,
  a claim pins the key, then unsigned, replayed and older commits and a
  second claim are `Denied` with the installed image kept) and the image,
  key and `min_version` survive a restart, for an Ed25519 and a P-256
  pinned key alike (TK1: the key's own algorithm verifies, a signature by
  the other kind or another key is `Denied`); an unreadable trust record
  refuses installs and claims `Unavailable`; the regions are whole
  sectors —
  `service::tests::pn5_sys_info_names_the_linux_node_and_fw_keys_are_not_found`,
  `pn5_signed_uploads_follow_the_base_firmware_trust_rules_and_survive_restart`,
  `pn5_a_p256_key_claims_and_signs_as_on_a_board_and_survives_restart`,
  `pn5_an_unreadable_trust_record_refuses_installs`;
  `layout::tests::pn5_regions_are_whole_sectors_and_do_not_overlap`
  *(mw-posix-node)*.
- [x] PN6 The payload device publishes into a bounded outbox (64, dropping
  the newest and counting; `sys/...` keys `InvalidKey`; more than one
  serial frame `InvalidArgument`), logs on `sys/log` cut to one frame on a
  character boundary, reads the clock, accepts `serve` for non-`sys` keys,
  answers `node_id`, runs four software timers as `Timer` events, and
  answers every peripheral call `Unsupported` —
  `device::tests::pn6_publish_log_clock_serve_and_node_id`,
  `pn6_the_outbox_is_bounded_and_drops_the_newest`,
  `pn6_timers_fire_as_events_and_peripherals_are_unsupported`
  *(mw-posix-node)*.
- [x] PN7 The controller, with the real interpreter: a started payload's
  served key answers through `on_request` with the node id, other keys
  are `NotFound`, a subscribed publication reaches `on_message`, `tick`
  and timer 0 run when due and `next_wake_us` says when; a trap in a
  request answers `Internal` and leaves its keys `Unavailable` until a
  restart, as after a stop, and an upload clears them (`NotFound`); a
  `begin` while running stops the payload; an installed payload starts at
  boot; an image that is not WASM or wants more memory than the cap fails
  to start with `Internal` —
  `controller::tests::pn7_a_started_payload_serves_publishes_ticks_and_fires_timers`,
  `pn7_traps_stop_and_uploads_end_the_run_and_settle_the_served_keys`,
  `pn7_an_installed_payload_starts_at_boot_and_bad_images_fail_to_start`
  *(mw-posix-node)*.
- [x] PN8 End to end in one process, the device thread on a real state
  directory, the gateway on the other end of a `ChannelIo` pair (started
  with its control counter store and floor, the store under the node's
  state) and Zenoh on loopback: through `gw/sys` as the runner calls it,
  `sys/info` reports the node; a claim through `gw/sys` is `Denied` even
  for the updater, and the claim with the golden vector's test key goes
  over the local link; a caller that is not an updater, or anonymous, is
  `Denied`; the updater's unsigned upload of the WAT fixture is `Denied`
  and a signed one installs; an unsigned start is `Denied`, a signed one
  runs the payload and its replay is `Denied`; its tick publications
  arrive on the cluster session, a cluster sample on the downlink filter
  comes back republished, its ABI 5 served key answers over the local link
  with the node id, `sys/log` holds its lines and an unsigned stop is
  `Denied`; stopping syncs the flash and the accepted counter is in the
  gateway's store; after a restart on the same directory the payload
  starts by itself and a replayed commit and a second claim are `Denied` —
  `posix-node/tests/node.rs`:
  `pn8_a_signed_payload_through_gw_sys_publishes_to_zenoh_and_serves`;
  `config::tests::pn1_the_gateway_state_defaults_under_the_node_state`
  *(mw-posix-node)*.
- [x] PN9 The crate is host only: no embedded feature set depends on it,
  and of `middleware`'s embedded features it enables only `serial`,
  `trust` and `espnow` (esp-base's core always builds the ESP-NOW frame
  codec) beside `zenoh` — `scripts/check-features.sh` (block "PN9", and
  `mw-posix-node` in `CLOUD_CRATES` for every F1 set).
- [x] PN10 It builds for the Pi's target: `cargo check --target
  aarch64-unknown-linux-musl -p mw-posix-node` type-checks (the `psm` build
  script needs a C compiler for the target: `CC_aarch64_unknown_linux_musl`
  pointing at any aarch64 GCC or clang will do for a check). A linked
  static binary is the nix package's job (`nix/binaries.nix` entry
  `mw-posix-node`).
- [ ] PN11 On a Pi Zero 2 W or Pi 3: the node starts from the SD image,
  binds in the cluster, takes a signed upload through `gw/sys` and keeps
  its payload and key across a power cut. Not yet run on hardware.
- [ ] PN12 Peripherals through the kernel's character devices (GPIO on
  `/dev/gpiochipN`, SPI on `/dev/spidevB.C`, I2C on `/dev/i2c-N`) with a
  pin policy for the Pi's header. Not implemented: every peripheral call
  is `Unsupported` (PN6).
- [ ] PN13 The cluster reaches a payload's served keys. Not possible
  through the gateway as of this change: `gw/sys` passes `sys/...` keys
  only (RG12), so a served `app/...` key answers over the local link
  alone (PN8). Needs an additive gateway kind that forwards requests on
  the device's served keys.
- [x] PN14 The manifest names the board: `sys/manifest` carries a `BOARD`
  record (tag 11, [`BoardName`], at most 32 bytes of UTF-8) read from
  `/proc/device-tree/model` (`ZynqMP KD240 revA/B/1`, `Raspberry Pi 4
  Model B Rev 1.4`), and none without a device tree; `sys/info`'s chip
  stays the architecture (`linux-aarch64`). The web console decodes it
  (`decodeManifest` `board`) and shows it. *(mw-posix-node
  `pn14_the_manifest_names_the_board`, middleware `mf6_board_names`, web
  `nodeManifest.test.ts`)*
- [x] PN16 Drivers (`driver::Driver`): a node runs one,
  `MW_POSIX_NODE_DRIVER` = `none` (default), `sim` or `kd240`. The
  controller serves its points on `sys/manifest/cm` and counts them in
  the manifest; passes what the payload publishes on a `drv/<point>` key
  to the driver and never to a link (a write the driver refuses is
  logged); delivers what the driver reads on `drv/<point>` to a payload
  subscribed there, with a snapshot of every input at the start; and
  refuses a start whose driver targets name a missing point or one of
  another kind or flow (`driver::check_binding`), logging why.
  *(mw-posix-node `pn16_*`)*
- [x] PN17 The simulator (moved out of middleware to the lathe repo, `kd240/emco-posix-node/src/sim.rs`, which registers it as `emco-sim`; middleware keeps only the `Driver` trait and `app::main_with_drivers`). It models the EMCO PC Turn 50:
  X and Z positions in step counts, reference switches, a spindle that
  ramps, a turret that indexes, the e-stop chain and a segment queue.
  Without limit switches an axis driven past its mechanical stop stalls
  and its count runs on (the real machine loses position the same way);
  with them, the switch stops motion cleanly. Motion stops on the e-stop
  or a limit until the chain is closed and the payload flushes. A payload
  bound to it homes an axis onto its reference switch. *(mw-posix-node
  `pn17_*`)*
- [x] PN18 The KD240 driver (`driver::kd240`) is **input only**: GPIO
  lines through `/dev/gpiochipN` (`MW_POSIX_NODE_KD240_INPUTS`,
  `point=chip:offset[:low]`) and `pl_present` (a UIO device named
  `emco…`, the PL check overlay); every point flows in and every write is
  refused. *(mw-posix-node `pn18_*`)* Not yet run on the board.
- [x] PN20 A Linux node gives a payload 16 subscriptions
  (`wasm_abi::SLOT_MAX`) and `MW_POSIX_NODE_FUEL_PER_CALL` instructions
  per call (default 20 M, twenty times a microcontroller's): a process
  model compiles a program in one call. *(mw-posix-node
  `pn1_fuel_per_call_has_a_linux_default_and_bounds`)*
- [ ] PN19 A LinuxCNC driver (segments as queued MDI moves, its pins as
  points). Not implemented.
- [x] PN15 The rename keeps what a node had: every `MW_POSIX_NODE_*`
  variable is still read as `MW_PI_NODE_*` when unset (and warned about),
  the default state directory falls back to `/var/lib/mw-pi-node` when
  only that exists (the NixOS module moves it once), and the node id's
  hash domain stays `mw-pi-node/node-id/v1` so ids do not change.
  *(mw-posix-node `pn1_the_old_names_still_work_and_are_reported`,
  `pn1_an_existing_old_state_directory_is_kept`,
  `node_ids_survive_the_rename`)*

### Native payloads (Linux) (`sys/native/*`, NP…)

A WASM payload cannot open a socket, a file or a camera, and a video or
audio stream has no business passing through an interpreter 512 bytes at a
time. A Linux node therefore also takes one **native payload**: a signed
executable that `mw-posix-node` stores, verifies and runs as a supervised
child process beside its WASM payload. The data path of such a payload
(ffmpeg, a file system, a device) is its own native code; only its control
surface (publications, served keys) crosses the node.

Decisions, and why:

- **No trust on first use.** A WASM payload is confined by the
  interpreter, so an unclaimed board takes one unsigned. A native
  executable runs with the node's own rights, so an unclaimed node answers
  `sys/native/info` and refuses every other native key on every link, the
  local serial port included. Claim it first; after that only the pinned
  key's release cert of kind `native` (`CertKind::Native`, 4) for the
  node's own chip installs anything, on any link.
- **Files, not the flash model.** The two-slot payload store holds
  252 KiB; an executable is megabytes (a recorder with a static ffmpeg is
  13 MB). `<state>/native/` holds `exe-a`, `exe-b`, the transfer
  (`incoming`), a CRC-protected `record` and the payload's `data/`.
  `MW_POSIX_NODE_NATIVE_MAX_BYTES` bounds an image (default 64 MiB, 64 KiB
  to 1 GiB).
- **Off unless asked for.** `MW_POSIX_NODE_NATIVE=1` turns it on; without
  it the keys are not served and nothing under `native/` is run.
- **The link is the child's stdin and stdout**, carrying the serial
  protocol's frames. No socket, no port, no credential to hand over, and
  the payload side needs only the frame codec (`mw-native-payload`, which
  links neither Zenoh nor tokio).
- **Not a sandbox.** The child runs as the node's user. Confinement is the
  service's (systemd hardening, the system user); the node adds the trust
  gate, a cleared environment and supervision.

- [x] NP1 The wire (`middleware::native`): `info`, `begin`
  `[len][version][sha256]`, `chunk` `[offset][data]` in order, `commit`
  `[cert][signature]`, `start` and `stop` (empty, or a `SignedControl`
  with `ControlOp::NativeStart`/`NativeStop`). `Command::parse` refuses
  malformed bodies and unknown keys without panicking. *(middleware
  `np1_every_command_round_trips_on_its_key`,
  `np1_info_round_trips_and_names_every_state`,
  `np1_malformed_bodies_and_unknown_keys_are_refused`,
  `np1_the_control_ops_have_their_keys`)*
- [x] NP2 Settings: `MW_POSIX_NODE_NATIVE`, `MW_POSIX_NODE_NATIVE_MAX_BYTES`
  and `MW_POSIX_NODE_NATIVE_ENV` (the names of the node's variables the
  payload is handed; it also gets `PATH`, `MW_NODE_ID`, `MW_PAYLOAD_DATA`
  and `MW_PAYLOAD_VERSION`, and nothing else). A malformed value names its
  variable. *(mw-posix-node `np2_native_payloads_are_off_unless_asked_for`,
  `np2_malformed_native_settings_name_the_variable`,
  `np2_the_payload_is_handed_path_and_the_named_variables_that_exist`)*
- [x] NP3 An unclaimed node refuses everything but `info`, on every link.
  *(mw-posix-node
  `np3_an_unclaimed_node_refuses_everything_but_info_on_every_link`)*
- [x] NP4 A transfer is bounded and ordered, and a commit needs the pinned
  key's native release cert for exactly this chip, length and SHA-256,
  with a version above the floor. *(mw-posix-node
  `np4_chunks_arrive_in_order_within_the_declared_length_and_capacity`,
  `np4_a_commit_needs_the_pinned_keys_native_release_of_exactly_this_image`)*
- [x] NP5 The store keeps two slots and survives a restart: a commit
  renames the transfer over the inactive slot and then replaces the
  record, each synced, so a power cut leaves the old executable or the new
  one. A record that fails its CRC or format is not used. *(mw-posix-node
  `np5_the_store_keeps_two_slots_and_survives_a_restart`,
  `np5_the_record_codec_refuses_what_it_did_not_write`)*
- [x] NP6 The process: its own process group, working directory `data/`,
  stderr lines on `sys/log`; a payload that ends by itself is started
  again after a doubling wait (1 s to 60 s); a stop closes the link, sends
  SIGTERM to the group and SIGKILL after the grace; what it publishes
  leaves as a payload's publications do (never `sys/` or `drv/`), and
  requests on keys no WASM payload serves, and publications, reach it.
  *(mw-posix-node
  `np6_a_started_payload_runs_with_the_nodes_environment_and_its_lines_are_logged`,
  `np6_what_the_payload_publishes_leaves_and_requests_and_publications_reach_it`,
  `np6_a_payload_that_ends_is_started_again_after_a_doubling_wait`,
  `np6_a_payload_that_ignores_the_stop_is_killed_with_what_it_started`)*
- [x] NP7 What runs is verified before every start (boot, request,
  restart): the stored file is hashed again and its cert checked against
  the key pinned now, so an executable changed on disk, or left from
  before a re-key, does not run. *(mw-posix-node
  `np7_what_runs_is_verified_against_the_pinned_key_before_every_start`,
  `np7_an_image_that_cannot_be_executed_is_reported_not_run`)*
- [x] NP8 The native keys are served straight to the controller, like
  `sys/os/*` (the gateway's updater gate does not know them), with room
  for a 64 KiB chunk over Zenoh; over the network `start` and `stop` are
  signed control requests with their own replay counter. *(mw-posix-node
  `np8_the_native_keys_are_served_direct_with_room_for_a_chunk`,
  `np8_over_the_network_start_and_stop_are_signed_control_requests`)*
- [x] NP9 The payload side (`mw-native-payload`): `stdio`, `Outbound`
  (publish, respond, the `Publisher` trait), `Inbound`, `serve`; and the
  demo payload, built and run by a real node host as a real child.
  *(mw-native-payload
  `np9_publications_and_responses_are_frames_the_node_reads`,
  `np9_inbound_yields_requests_and_publications_and_skips_noise`,
  `np9_serve_answers_with_the_handler_until_the_link_ends`,
  `np9_the_publisher_trait_publishes_through_the_link`,
  `np9_the_node_runs_the_demo_payload_and_they_speak_over_its_stdio`;
  mw-posix-node
  `np9_the_controller_gates_routes_and_carries_a_native_payload`)*
- [x] NP10 `mwctl native info|install <EXE> [--start] [--version N]|start|stop`:
  install signs a native release with the signer, and refuses before
  sending an executable built for another chip (its ELF header against
  the node's `sys/info`) or one larger than the node's capacity. *(mwctl
  `np10_parses_the_native_commands`,
  `np10_a_release_is_the_signers_native_cert_for_the_chip_and_the_image`,
  `np10_install_sends_begin_ordered_chunks_and_the_cert`,
  `np10_install_refuses_before_sending_what_the_node_would_refuse`,
  `np10_info_lines_and_the_chip_of_an_executable`)*
- [x] NP11 Run on a Linux machine as the README's local try describes (a
  PTY pair, a zenohd, `MW_POSIX_NODE_NATIVE=1`), with a 13 MB static
  executable: refused while the node was unclaimed; installed over the
  serial port in 9 s and over Zenoh in under 1 s; a release signed by
  another key refused at commit with the old one left running; requests
  on its `app/...` keys answered over the local port and its publications
  seen on the router; running again after the node restarted. Not run on
  a Pi or a KD240.
- [ ] NP12 A pass of `mw-update` does not carry a native payload (it
  skips one and says so): fleet updates of native payloads through the
  admin server are future work. A native payload's served keys are no
  more reachable from the cluster than a WASM payload's (PN13).

### micro:bit v2 base firmware (`firmware-nrf52/`)

The BBC micro:bit v2 (nRF52833, 128 KB RAM) answers the protocol over the DAPLink
VCOM. Native USB is not wired to the connector on v2, so the VCOM is the host link.

- **Wiring:** nRF TX = P0.06 (to the host), nRF RX = P1.08 (from the host), 115200 8N1.
  The DAPLink's UART pins are the schematic's `UART_INT_RX`/`UART_INT_TX`, named from the
  interface side.
- **Pin policy (`board-pins` `MICROBIT`):** payload pins are the ring pins P0.02–P0.04
  (ADC 0–2) and the external I2C pair (SCL P0.26, SDA P1.00). Reserved: the console UART,
  the LED matrix (rows P0.21 P0.22 P0.15 P0.24 P0.19; columns P0.28 P0.11 P0.31 P0.30
  P1.05), buttons A/B (P0.14, P0.23), NFC (P0.09, P0.10), the accessibility strap (P0.12),
  the on-board sensor bus (P0.16, P0.08), speaker, microphone and sensor interrupt.
- **Answers:** `sys/info` (node id from FICR `DEVICEID`), `sys/board`, `sys/manifest`
  (no payload runtime, serial link). `sys/trust` and payload storage are not implemented,
  so `payload capacity` is 0.
- **Finding 1, embassy-nrf:** `embassy-nrf` default feature `rt` must stay enabled; without
  it the RTC1 vector hangs in cortex-m-rt's default handler.
- **Finding 2, embassy-nrf:** `BufferedUarte` never transmitted on this board. RX uses
  `split_with_idle` and `read_until_idle`.
- **The open-time glitch and its fix:** the nRF RX sees UARTE framing errors
  (`uarte::Error::Io`) when a host writes a lone `0x00` resync byte and then the frame
  immediately after it, as separate writes. The failed frame is dropped. Measured with the
  unmodified firmware: 95/200 (47.5%) and 93/200 (46.5%) fresh `mwctl info` replies; a
  held session lost 9/20 requests. The same frames as one write (the `0x00` and the frame
  in one `write()`) gave 200/200 in three 200-run passes and 40/40 held. The fix is in
  `mwctl`'s serial `Link::write` (`tools/mwctl/src/link.rs`), which sends the first write
  with the sync byte in it. The protocol bytes are unchanged. The firmware needs no change.
  Firmware-only mitigations did not reach the metric: a pull-up on P1.08 changed nothing
  (10/20 held); an RX that rearms after each error reached 65/100 fresh; both together
  were 20/20 and 12/20 in two held runs.
- **Regression:** `tests/hil/test_boards.py::test_open_reliability` runs 20 fresh
  `mwctl info` on `nrf52833` boards and requires all to reply.

### STM32 base firmware (`firmware-stm32/`, ST…)

The first STM32 board is the BigTreeTech EBB42 CAN v1.2 (STM32G0B1CB,
Cortex-M0+, 128 KB flash, 144 KB RAM; a TMC2209, a MAX31865, an ADXL345,
CAN and USB-C). The firmware answers the protocol on the USB-C port as a
CDC-ACM serial port; like the micro:bit firmware it has no payload runtime
yet (`+no-wasm`, payload capacity 0).

- **Crate:** `stm32-base`, a standalone workspace (`thumbv6m-none-eabi`).
  The library `stm32_base` is the pure core (board profile, `sys/*`
  handler, request routing, node id, USB constants), tested on the host
  with `cargo host-test`; `src/main.rs` (feature `shell`) brings up clocks
  and USB and runs `link::respond` on every frame. Both roots forbid
  `unsafe`; the core also denies `unwrap`, `expect`, `panic!` and unchecked
  indexing outside tests.
- **Clocks:** HSI16 → PLL → 64 MHz; USB from HSI48 trimmed by the CRS to
  the host's start-of-frame, so no crystal is assumed.
- **USB:** pid.codes' open-source VID 0x1209 with the shared test PID
  0x0001, product `stm32-base`, serial number the chip's UID in hex.
  Because the PID is shared, hosts (the HIL suite) match the product string
  and the CDC control interface as well.
- **Node id:** the 96-bit UID folded to 8 bytes (bytes 8–11 XORed into
  0–3), so every UID bit reaches it.
- **Pins (`board-pins` `EBB42`, `by_chip("stm32g0b1")`):** payload pin `n`
  is `port · 16 + line` (`board_pins::stm32`: PA0 = 0 … PD15 = 63; PF0–PF2,
  the oscillator and NRST, are past 63). Payload pins: FAN1 PA0, FAN2 PA1
  (low-side MOSFET outputs), TH0 PA3 (ADC channel 0), PB3–PB9 (endstop,
  probe, filament sensor, I2C1 SCL PB6 / SDA PB7). Reserved: USB, SWD, CAN
  (PB0/PB1), the TMC2209 (PD0–PD2, UART PA15), the heater (PB13), the
  MAX31865 (PA4–PA7), the ADXL345 (PB2, PB10–PB12), the RGB LED (PD3) and
  the pins on no header. The header assignments follow BigTreeTech's
  sample configuration for the v1.2 board and have not been probed on a
  board.
- **Applications:** a firmware for the same board (the pickup winder) puts
  its own keys beside the system ones with `requests::Node`: keys under
  `sys/` always go to the base handler and never reach the application.
- **Install:** `just provision build stm32g0b1`, then `just provision stm32
  <VID:PID[:SERIAL]>` (SWD, probe-rs) or `just provision stm32-dfu` (the
  ROM's USB DFU: hold BOOT, press RESET). Both write internal flash only
  (NF5).

#### Requirements

- [x] ST1 The EBB42 pin map: 41 GPIOs in the payload range, ten payload
  pins, every reserved pin with a reason and the reasons covering exactly
  the reserved mask, TH0 as ADC channel 0, I2C1 on PB7/PB6 —
  `board-pins` `boards::tests::st1_ebb42_map`, `stm32::tests::numbers_round_trip_for_every_pin`,
  `boards::tests::chip_names_select_maps`.
- [x] ST2 `sys/board` is the map's pin classes, no runtime, no PWM, no UART
  pins — `board::tests::st2_board_info_is_the_ebb42_map`.
- [x] ST3 The node id depends on every UID byte — `board::tests::st3_node_id_uses_every_uid_byte`.
- [x] ST4 `sys/info` reports chip `stm32g0b1`, `+no-wasm`, capacity 0, the
  node id and no capabilities — `requests::tests::st4_sys_info_reports_the_chip_firmware_and_node`.
- [x] ST5 `sys/board` and `sys/manifest` decode with the middleware's own
  decoders — `requests::tests::st5_sys_board_and_manifest_decode`.
- [x] ST6 A body on a system key is `InvalidRequest`; other keys, including
  `sys/payload/*` and `sys/fw/*`, are `NotFound` —
  `requests::tests::st6_bodies_on_system_keys_are_invalid_and_other_keys_not_found`.
- [x] ST7 An undersized response buffer is `BufferTooSmall`, never a
  truncation — `requests::tests::st7_small_buffers_are_reported_not_truncated`.
- [x] ST8 `Node` routes `sys/…` (segment-wise, not `system/…`) to the base
  handler and never to the application, everything else to the
  application — `requests::tests::st8_node_routes_sys_to_the_system_and_the_rest_to_the_app`.
- [x] ST9 Only requests are answered — `requests::tests::st9_respond_answers_requests_only`.
- [x] ST10 End to end: a host `SerialLink` reads `sys/info`, `sys/board` and
  an application key from the device loop over an in-memory cable with
  USB-sized short reads — `requests::tests::st10_a_host_reads_the_board_over_the_serial_link`.
- [x] ST11 The HIL suite recognises the board by VID:PID, product and
  interface only, and treats it as protocol-only —
  `tests/hil/test_parsers.py::test_stm32_base_is_matched_by_product_and_interface_only`.
- [ ] ST12 On hardware: enumerates as CDC-ACM; `mwctl info`, `mwctl board`
  and `mwctl manifest` answer; the HIL suite passes. Not yet run.

### i.MX RT base firmware (`firmware-imxrt/`)

The base firmware for the NXP MIMXRT1050-EVKB (i.MX RT1052, Cortex-M7,
512 KiB FlexRAM, 64 MiB HyperFlash S26KS512S on FlexSPI, 32 MiB SDRAM).
It speaks the protocol of the ESP and RP base firmwares, unchanged, over
LPUART1 at 115200 baud, which the board's OpenSDA debugger exposes as a
USB virtual COM port, so `mwctl --port /dev/ttyACM0` works against it as
it does against esp-base. The request decisions come from `esp-base`'s
library (`dispatch`, `store`, `image`, `trust_store`, `start`) as on the
RP base firmware; this crate adds the RT1050's flash map, boot header,
HyperFlash driver, A/B bootloader and board profile.

The HAL is embassy-nxp (`mimxrt1062` feature, pinned git revision: the
crate is not on crates.io). It gives a safe `init` (peripheral
singletons), the embassy executor, a PIT time driver (24 MHz oscillator /
24 = 1 MHz, independent of the boot clocks) and, with `unstable-pac`, the
chiptool PAC through which every register is read and written without
`unsafe`. `imxrt-ral` and `imxrt-iomuxc` were not used: their peripheral
instances and pads are only reachable through `unsafe` constructors. The
RT1062 register map is a superset of the RT1052's for the blocks used
(CCM, IOMUXC, GPIO1–5, LPUART, LPI2C, LPSPI, ADC, PIT, FlexSPI); blocks
the RT1052 lacks (GPIO6–9, OCRAM2, FlexSPI2) are never touched, and on
i.MX RT an access to a block whose clock gate is off stalls the bus until
a power cycle, so nothing reads a peripheral before enabling its clock.
The firmware (with the WASM runtime, about 630 KB like the RP2350's) is
larger than the 512 KiB FlexRAM, and the HyperFlash cannot be read while
it erases or programs, so the firmware never executes from HyperFlash: it
is linked to run from the board's SDRAM (MT48LC16M16A2, 32 MiB at
0x80000000), with its stack and hot statics in DTCM and the payload heap
in SDRAM, I and D caches on. The bootloader is linked by `imxrt-rt`
(`Family::Imxrt1050`), copied to ITCM by its startup.

#### Boot, A/B slots and the bootloader

The RT1050 boot ROM boots one image at a fixed place (FCB at 0, IVT at
0x1000) and has no A/B support (unlike the RP2350's). A small bootloader
lives in HyperFlash block 0 with the boot header; the boot ROM boots it,
and it boots one of two firmware slots:

1. It reads the update record (the persisted `middleware::fw_ota` record:
   anti-rollback floor, confirmed slot, pending update and its trial
   attempts).
2. It checks the candidate slot: the slot image header (magic, header
   version, image version, length, SHA-256) must be well formed and fit
   the slot. It copies the image into SDRAM at the firmware's link
   address and the SHA-256 of that copy must match, so what was checked
   is what runs. A slot that fails is never booted.
3. A pending update not yet tried boots once on trial: the attempt is
   persisted before the jump, with the watchdog armed. A trial that ends
   in a reset without `sys/fw/confirm` (the watchdog, a panic, a power
   cut) rolls back: the next boot runs the confirmed slot. A confirmed
   slot that fails its check boots the other slot if that one passes.
4. It jumps: VTOR, MSP and the reset vector of the copy's vector table.

The jump is the firmware's one `unsafe` operation (`cortex_m::asm::bootload`),
an explicit exception to the project's no-`unsafe` rule, agreed for the
bootloader only: Rust has no safe way to transfer control to another
image, and without it A/B needs a swap that rewrites the running slot (a
power cut during that rewrite bricks the board). The bootloader crate is
`#![deny(unsafe_code)]` with a single `#[allow(unsafe_code)]` on the jump
function, whose rustdoc states the invariants checked before it is
called (the copy passed step 2, its vector table's SP is in RAM and its
reset vector inside the copy). Everything before the jump is pure,
host-tested decision code (`imxrt_base::ab`). The bootloader is never
updated over the air; it is written by factory flashing only.

Because the image runs from its SDRAM copy, one build serves both slots
(the RT1050 cannot remap flash addresses, so slot-linked images would
need two builds per release). `sys/fw/begin` answers the inactive slot,
as on the RP2350. The update
protocol is `middleware::fw_ota`'s unchanged (`sys/fw/*`, signed commit
by the pinned key, `min_version` floor, trial and confirm); the RP2350's
picobin checks move behind an image-format trait so the RT1050 plugs in
its own header, and the RP2350 behaviour and its tests stay as they are.

#### Flash map

HyperFlash, 64 MiB at 0x60000000, erased in 256 KiB blocks (the uniform
sectors of the S26KS512S; checked against the chip's CFI on hardware,
RT13). Every region is whole blocks (`layout::FlashMap::check`); the
exact offsets are `imxrt_base::layout`'s.

| region | contents |
|---|---|
| block 0 | FCB (0x0), IVT, boot data and DCD (0x1000), the bootloader (from 0x2000) |
| update record | two blocks, written alternately (a power cut leaves the old or the new record) |
| slot A, slot B | two equal firmware slots, each a slot image header followed by the SDRAM-linked image |
| trust record | two blocks (esp-base's trust store) |
| config | two blocks, written alternately: the board configuration record (the Zenoh endpoint, `sys/zenoh/endpoint`) |
| payload store | esp-base's two-slot store, the ESP partition's 124 KiB slot capacity |

The FCB is the board's factory one (HyperFlash, DQS sampling, DDR, word
addressed, 64 MiB), built from typed fields by `boot_header` and placed
at link time from an object file `build.rs` writes, so no `unsafe`
`#[link_section]` static is needed. The DCD (device configuration data,
which the boot ROM executes before the bootloader) is the SDRAM setup of
NXP's SDK for this board (`evkbimxrt1050` `dcd.c`, BSD-3-Clause): SEMC
clock, pads and the SDRAM's mode registers.

#### Board peripherals

Payload pins are the EVKB's logical board pins, mapped to pads by
`board_pins::boards::RT1050_EVKB` (the table and its sources are in that
module's rustdoc, taken from NXP's MCUXpresso SDK board files for the
`evkbimxrt1050`): the Arduino header's digital pins, its analog inputs on
ADC1, the USER LED (D18) and the USER button (SW8). I2C bus 0 is LPI2C1
on the Arduino A4/A5 pins (also the FXOS8700CQ accelerometer), SPI bus 0
is LPSPI1 on the Arduino D10–D13 pins. LPUART1 (the console and protocol
link) and the HyperFlash, SDRAM and boot pins are reserved.

#### Requirements

- [x] RT1 `boot_header` builds the FCB from typed fields (HyperFlash, DQS
  read sampling, DDR, word addressable, 64 MiB, the HyperFlash read
  sequence in the LUT) byte-identical to the board's factory FCB
  (`firmware-imxrt/fixtures/rt1050-evkb-factory-fcb.bin`, read from the
  board over SWD) —
  `boot_header::fcb::tests::rt1_fcb_matches_the_factory_block`,
  `rt1_fcb_fields_at_the_boot_rom_offsets`, `rt1_fcb_fields_are_independent`.
- [x] RT2 `boot_header` builds the IVT, boot data and DCD for the
  bootloader: tag, version, entry (the vector table), DCD and self
  pointers, boot data (start, length, plugin flag), at the offsets the
  boot ROM reads; the DCD's commands are the SDK's SDRAM setup, in the
  boot ROM's DCD encoding (header, write-data and check-data commands,
  big-endian); a length past the flash or a misaligned entry is refused —
  `boot_header::evkb_sdram::tests::rt2_dcd_is_the_sdk_sdram_setup` (byte-identical
  to the SDK `dcd.c`, `fixtures/evkbimxrt1050-dcd.bin`),
  `rt2_dcd_maps_sdram_at_0x8000_0000`; `boot_header::dcd::tests::*`;
  `boot_header::ivt::tests::rt2_ivt_fields_at_the_boot_rom_offsets`,
  `rt2_ivt_refuses_bad_length_or_entry`;
  `boot_header::tests::rt2_boot_region_places_fcb_ivt_boot_data_and_dcd`,
  `rt2_boot_region_refuses_bad_images`, `rt2_dcd_fits_before_the_bootloader`.
- [x] RT3 The flash map is whole 256 KiB blocks, inside the 64 MiB
  HyperFlash, free of overlaps, with block 0 for the bootloader, a
  two-block update record, two equal firmware slots, a two-block trust
  record and the payload store with the ESP payload capacity; the linker
  layouts of the bootloader and of the firmware (one SDRAM-linked build for
  both slots) match it —
  `layout::tests::rt3_the_evkb_map_is_whole_blocks_inside_the_flash_without_overlap`,
  `rt3_the_link_layouts_match_the_map` (`memory-app.x`, `boot-image.x` and
  `build.rs`'s bootloader region against the map), and the other `rt3_`
  tests of `layout` (adapters, refusals).
- [x] RT4 `hyperflash` encodes the FlexSPI LUT sequences for the
  S26KS512S (DDR read, register read, CFI entry and exit, word program
  with its unlock cycles, sector erase, status read) in the LUT
  instruction format, and plans every program as buffer writes that never
  cross the flash's write buffer, every erase as one block, every wait
  for status with a bound —
  `hyperflash::lut::tests::*`;
  `hyperflash::s26ks512s::tests::rt4_lut_matches_the_sdk_hyperflash_sequences`,
  `rt4_read_sequence_is_the_factory_one`, `rt4_no_chip_erase_in_the_lut`;
  `hyperflash::plan::tests::rt4_program_chunks_never_cross_the_write_buffer`,
  `rt4_erase_is_one_sector_per_command`, `rt4_program_refuses_odd_or_out_of_range`;
  `hyperflash::status::tests::rt4_status_wait_is_bounded`;
  `hyperflash::cfi::tests::*`.
- [x] RT5 The slot image header: a well-formed header gives the image's
  version, length and SHA-256; a bad magic or header version, a length
  past the slot or the SDRAM image region, or a hash that does not match
  is refused, each with its own reason —
  `ab::header::tests::rt5_a_well_formed_header_gives_version_length_and_hash_and_the_copy_is_the_image`,
  `rt5_each_defect_is_refused_with_its_own_reason`,
  `rt5_an_image_filling_the_slot_exactly_is_accepted`.
- [x] RT6 The boot decision: the confirmed slot boots when it passes its
  check; a pending update boots once on trial with the attempt persisted
  first; a trial that reset without confirm rolls back to the confirmed
  slot; a slot that fails its check never boots and the other slot boots
  if it passes; a spent trial is never booted again, so a rollback slot
  that fails too is recovery (the user's choice over a last-resort
  retry of the trial); neither passing is recovery with each slot's
  reason —
  `ab::boot::tests::rt6_the_confirmed_slot_boots_when_it_passes`,
  `rt6_a_pending_update_boots_once_on_trial_with_the_attempt_persisted_first`,
  `rt6_an_unconfirmed_trial_rolls_back`,
  `rt6_a_failing_slot_never_boots_and_the_other_boots_if_it_passes`,
  `rt6_neither_slot_passing_is_recovery_with_both_reasons`;
  `ab::record::tests::rt6_saves_alternate_blocks_and_load_takes_the_newest`.
- [x] RT7 `fw_ota` checks images through a trait: the RP2350's picobin
  checks are one implementation (every RP2350 test unchanged and
  passing), the RT1050 header another; the RT1050 platform answers
  `begin` with the inactive slot, refuses at commit an image whose header
  does not match what was received, and on `reboot` and `confirm` writes
  the record the bootloader reads —
  `fw_ota::format` (`ImageFormat`, `Picobin` for the RP2350:
  firmware-rp 71 tests unchanged);
  `ab::tests::rt7_a_full_update_trial_and_confirm`,
  `rt7_commit_refuses_an_image_whose_header_does_not_match_what_was_received`,
  `rt7_each_slot_block_is_erased_once_before_its_first_program_and_the_header_is_written_last`,
  `rt7_an_unconfirmed_trial_or_an_abort_rolls_back_and_the_record_settles`,
  `rt7_a_fallback_boot_records_the_running_slot_so_the_next_update_still_boots_on_trial`,
  `rt7_the_platform_refuses_the_running_slot_and_a_foreign_geometry`.
- [x] RT8 Power loss: a cut at every flash operation of an update (begin,
  chunks, commit, reboot, the bootloader's attempt write, confirm) leaves
  a state the next boot recovers to a bootable, verified slot (RAM flash
  model with power-cut injection) —
  `ab::tests::rt8_a_power_cut_at_every_flash_operation_leaves_a_bootable_verified_slot`
  (a cut at each of about 524 erase and write operations of factory boot,
  update, trial, confirm and settle, then three boots and a further
  update), `rt8_a_power_cut_during_the_bootloaders_attempt_write_keeps_the_board_bootable`;
  `ab::record::tests::rt8_a_cut_save_leaves_the_old_record_or_the_new_one`.
- [x] RT9 The bootloader fits block 0 after the boot header and its only
  `unsafe` is the jump (`#![deny(unsafe_code)]`, one allowed function) —
  the build gate: `build.sh`'s `cargo build --features boot` links it
  into imxrt-rt's 256 KiB FLASH region (fails to link if larger; 26 832
  bytes on 2026-11-13, boot header included), checked against the map by
  `layout::tests::rt3_the_link_layouts_match_the_map`;
  `src/bin/imxrt-boot.rs` is `#![deny(unsafe_code)]` with one
  `#[allow(unsafe_code)]` on `jump` (every other crate file, the library,
  the firmware and the flasher, is `#![forbid(unsafe_code)]`).
- [x] RT10 `board_pins::boards::RT1050_EVKB`: the logical pins, their
  pads, reserved and input-only pins, ADC channels, I2C bus 0 (LPI2C1)
  and the SPI routing (LPSPI1) follow the SDK board files; the map is
  offered through `by_chip("rt1050")` —
  board-pins `imxrt::evkb::tests::rt10_arduino_pins_map_to_the_sdk_pads`,
  `rt10_peripheral_functions_match_the_sdk_iomuxc_macros`,
  `rt10_analog_inputs_are_adc1`, `rt10_no_logical_pin_reaches_a_board_pad`;
  `imxrt::tests::rt10_pad_rules_match_the_sdk_iomuxc_macros`;
  `boards::tests::rt10_rt1050_evkb_map`;
  `spi::tests::rt10_lpspi1_is_fixed_to_arduino_d13_d11_d12`. The ADC1
  inputs of A2–A5 follow the RT1050 pad rule; no SDK file confirms them.
- [x] RT11 The board profile: chip name `rt1050`, the payload heap in
  SDRAM outside the firmware's run copy and statics, the RP2350's WASM
  caps (128 KiB memory, 64 KiB images) so a payload accepted for one
  runtime board loads on the others, the pin policy mapped to `AbiError`
  as on the other firmwares —
  `chip::tests::rt11_profile_is_the_rt1050_with_the_runtime`,
  `rt11_heap_plan_fits_the_sdram_and_matches_the_rp2350_caps`,
  `rt11_pin_policy_maps_to_abi_errors`, `rt11_adc_reads_a0_to_a5_on_adc1`,
  `rt11_i2c_bus_0_is_lpi2c1_on_a4_a5`, `rt11_spi_pins_resolve_onto_lpspi1`.
- [x] RT12 On the EVKB, the firmware serves the serial protocol on
  LPUART1 / the OpenSDA VCOM: `mwctl --port /dev/ttyACM0 info` reports
  the chip and node id — 2026-11-13: `mwctl --port
  /dev/serial/by-id/usb-SEGGER_J-Link_000621000000-if00 info` three times
  in a row: chip rt1050, node 310441d265f82484 (OCOTP CFG1:CFG0,
  `node::tests::rt12_node_id_is_the_fused_unique_id_high_word_first`), ABI
  v5, capacity 65536; an unsigned upload on the unclaimed board survived a
  WDOG1 reset; `trust claim` pinned a new key (kept across a reset); then
  an unsigned commit was `Denied` and a signed 20 014-byte upload (42
  chunks) installed. Receive is LPUART1's eDMA ring in DTCM, no interrupt
  (an IRQ handler would need `unsafe`): `app/uart.rs`.
- [x] RT13 On the EVKB, the HyperFlash driver reads the CFI (sector
  layout as RT3 assumes), erases and programs a scratch block and reads it
  back — 2026-11-12/13: the CFI query (QRY, 64 MiB, 512-byte write buffer,
  one region of 256 × 256 KiB sectors, typical sector erase 1 s, 4 s at
  most) and `imxrt_base::hyperflash`'s plans on sector 255 from a
  RAM-loaded probe; then the firmware's own driver
  (`imxrt_base::shell::flexspi::HyperFlash`, in `imxrt-flasher`) erased
  sector 255 (0x3FC0000), programmed 3 KiB of random data, read it back
  itself and `tools/flash.py` read it back over SWD through the FlexSPI
  window, both equal to the file; the same driver then programmed and
  verified the bootloader and slot A (RT14).
- [x] RT14 On the EVKB, the bootloader and a slot A image, programmed
  and read back over SWD against the ELFs, boot from HyperFlash (SW7 OFF,
  ON, ON, OFF): the DCD brings up SDRAM, the bootloader copies and checks
  slot A and the firmware serves RT12; with neither slot valid the
  bootloader boots nothing and prints each slot's reason on LPUART1 — the
  boot chain on 2026-11-13 (bootloader 26 832 bytes at 0x0, slot A at
  0x400000, programmed by `tools/flash.py` and read back byte-identical
  over SWD; `imxrt-boot: slot A v0.1 ... SHA-256 ok`, the firmware serving
  RT12). Fallback and recovery the same day: with the confirmed slot B's
  header erased the bootloader booted A (`slot A v0.4 ... SHA-256 ok`,
  `fw info`: B empty); with both erased it printed `RECOVERY: no bootable
  slot: A no image (bad magic), B no image (bad magic)` every 3 s and
  booted nothing.
- [x] RT15 On the EVKB, `mwctl fw update` installs a slot B image, it
  boots on trial and `confirm` keeps it; an unconfirmed trial reset rolls
  back to slot A — 2026-11-13: `mwctl fw update imxrt-base-0.2.slot --key`
  installed slot B in 11.4 s, the bootloader printed `slot B on trial
  v0.2`, mwctl confirmed it, and 70 s later (past the trial window) the
  board had not reset (`fw info`: B running, confirmed 0.2). Then v0.4 with
  `--no-reboot` and `fw reboot`: `slot A on trial v0.4`, not confirmed;
  within 75 s the RTWDOG reset the board, the bootloader read `pending A,
  rebooted: true, attempts: 1` and booted `slot B v0.2`, `fw info`: rolled
  back 0.4. The firmware arms the RTWDOG on a trial (60 s, LPO ÷256: CS
  0x35A0, TOVAL 7680 read back during the trial) and `sys/fw/confirm`
  stops it: `ab::watchdog::tests::rt15_*`; mwctl takes MWRT slot images
  (`fw::tests::rt15_*`, `fw_ota::rt_image::tests::rt15_*`). A signed fw
  commit raises `min_version` before the trial (shared `fw_ota`
  behaviour), so a rolled-back version cannot be sent again.
- [x] RT16 On the EVKB, a payload toggles an Arduino header pin (the
  USER LED shares GPIO_AD_B0_09 with the Ethernet PHY's reset and is
  reserved), reads the USER button, and reads the FXOS8700CQ's WHO_AM_I
  (0xC7) over I2C bus 0 — 2026-11-13, a 600-byte WAT payload: `i2c_open(0,
  100 kHz)` 0, `i2c_transfer(0x1F, [0x0D])` 0, WHO_AM_I 0xC7; D8
  (GPIO1_IO03) toggled every 250 ms, its pad following DR when read with
  SION set over SWD; SW8 read 1 released and 0 while the user held it.
  embassy-nxp's `Flex::set_level` writes DR_SET/DR_CLEAR, which the RT1052
  lacks, so outputs are a read-modify-write of DR (`app/device.rs`). Host
  tests: `pins::tests::rt16_gpio_modes_follow_the_esp_base_rules`,
  `periph::{i2c,spi,adc}::tests::rt16_*`, `requests::tests::rt16_*`.
- [x] SC1 The sample batch wire format: header fields, little-endian
  samples, round trip; truncated, unknown-version, count past the
  message or format/channels mismatches are refused; a gap in
  `first_index` is reported with its size — `stream::samples::tests::sc1_*`
  (header layout, i16/µ-law/levels round trips, each refusal, gaps).
- [x] SC2 `route_source` accepts `Imu` and `Microphone` configurations
  within their ranges and refuses others (`InvalidArgument`); the import
  table and ABI 1–5 modules are unchanged; `sys/info` carries the
  capability bit (bit 2 IMU, bit 3 microphone, beside the Colorlight
  line's bit 1 `BRIDGE`), which `mwctl info` prints as a `sources:` line
  and protocol-wasm `decodeDeviceInfo` names in `capNames` —
  `wasm_abi::route::tests::sc2_*`,
  `loader::tests::sc2_source_capability_bits`, mwctl
  `report::tests::info_notes_protocol_only_firmware`, web
  `protocol.test.ts` "round-trips sys/info", wasm-host
  `abi::tests::sc2_route_source_plans_imu_and_microphone_routes`, the SDK's
  `sc2_sampled_sources_validate_before_the_host`; every earlier test
  unchanged except `source_kinds_and_formats`, which asserted kind 2 was
  invalid (now kind 4).
- [x] SC3 A route that owns an I2C device makes a payload's transfer to
  that address `Busy` until the route stops — `route::I2cOwners`
  (`sc3_a_route_owns_its_i2c_device_until_it_stops`), wasm-host
  `link::tests::sc3_*` and `tests/sc3.rs` (busy until stopped, released
  when the device stops the route).
- [x] SC4 FXOS8700CQ core: the register plan for each rate and range,
  the conversion of raw 14-bit accelerometer and 16-bit magnetometer
  data to `i16` with the header's scale, the data-ready decision —
  `sensors::fxos8700::tests::sc4_*` and the route's batching
  `sensors::imu_route::tests::sc7_*` (whole batches with exact indices,
  not-ready re-polls, overruns counted, resynchronisation, rates the device
  lacks refused). Register values from the SDK as recalled; the plan
  verified on the board (SC7: WHO_AM_I 0xC7, ±2 g at 50 Hz reads 1 g).
- [x] SC5 WM8960 and SAI1 core: the codec register list for recording
  from the onboard microphone at each rate, the SAI clock dividers
  (8, 16, 32, 48 kHz from the audio PLL), fixed-point RMS and peak, and
  the µ-law encoder against the G.711 table — `sensors::{wm8960,sai,audio}::tests::sc5_*`
  (32 and 48 kHz take a 12.288 MHz MCLK: the codec's ADC dividers cannot
  make them from 6.144 MHz). Verified against the RT1052 SDK
  (`fsl_clock.c` `CLOCK_InitAudioPll`, `fsl_sai.c` `SAI_RxEnable`,
  `fsl_iomuxc.h`, `PERI_I2S.h`/`PERI_CCM*.h` bit positions), MicroPython's
  `ports/mimxrt/machine_i2s.c` and WM8960 notes for the MIMXRT boards and
  Zephyr's EVK pinctrl, then on the board (SC8). Corrected then: the
  microphone is on the codec's right input (`RMR` keeps word 1),
  `MISC2.AUDIO_DIV` is 0 for ÷1, the receiver takes DMA requests (`FRDE`,
  `RFW` 0), the transmitter has channel 0 enabled as the SDK configures
  it (`sensors::sai::tests::sc8_*`, `wm8960::tests::sc8_*`). The
  `fsl_wm8960.c` file itself was not available; its register list was
  checked field by field against the WM8960 register map.
- [x] SC6 `payload-sim` and the browser simulator offer a fake IMU (a
  deterministic tilt pattern) and a fake microphone (a tone and chirp),
  and a payload streaming either runs in both —
  `stream::samples::fake::tests::sc6_*`, payload-sim
  `sc6_a_payload_streams_the_fake_imu_and_microphone` and `tests/sc6.rs`,
  protocol-wasm `sc6_*`; `web/test/sensors.test.ts` (2 tests, the decoder's
  refusals and the simulator streaming both sources), with the whole web
  suite (334 tests) and `tsc --noEmit` passing on 2026-11-14 (vitest 5
  needs Node >= 20.12).
- [x] SC7 On the EVKB, flat on the bench the IMU stream reads about +1 g
  on Z and about −1 g upside down, at the configured rate — 2026-11-14,
  v0.53 (`wasm,usb,eth`): `firmware-imxrt/tests/payloads/imu.wat` (50 Hz,
  ±2 g, 3 channels, 10 samples per batch on `imu/raw`) through
  `RtDevice::route_samples` (`app/device.rs`: WHO_AM_I check, the route's
  plan over LPI2C1 at 400 kHz, polled from the controller loop's alarm,
  one STATUS+XYZ burst per poll), read with `mwctl monitor --samples` over
  USB CDC: 490 samples in 49 batches with no index gap, 48.98 Hz measured
  from the batch timestamps (the sensor's own ODR clock; 0 lost, 0 failed
  reads). Flat: mean X 0.081 g, Y −0.176 g, Z +1.029 g (16866 counts at
  16384/g), |g| 1.048; upside down (290 settled samples): X 0.076 g,
  Y −0.081 g, Z −0.924 g (Z offset +0.053 g, sensitivity 0.977). The same
  batches reached `examples/zenoh_board.rs --key imu/raw` over Ethernet
  (sequences 0..5, gap 0; `sys/info` caps 3 = SERVE | SOURCE_IMU, with
  SOURCE_IMU then bit 1). Since the merge with the Colorlight line, whose
  `Caps::BRIDGE` holds bit 1, SOURCE_IMU is bit 2 and SOURCE_MICROPHONE
  bit 3, so the same firmware reports caps 5 (and today's, with the
  microphone route, 13) — `loader::tests::sc2_source_capability_bits`.
  `sys/payload/stop` left CTRL_REG1 at 0x24 (ACTIVE 0; the part keeps DR
  and LNOISE, which change only in standby) as a payload read it back
  over I2C afterwards, its transfer to 0x1F no longer `Busy`.
  Found on the way: the stream contract's IMU scale is i16 full scale =
  ±range (`samples::accel_scale_ug`, 61 µg at ±2 g), while the core
  published 14-bit counts (4096/g): `fxos8700::Sample::write_to` now
  emits counts × 4 (the part's left-justified value), checked by
  `imu_route::tests::sc7_*` (value × header scale ≈ 1 g) and mwctl
  `report::tests::samples_lines_decode_imu_pcm_mulaw_and_levels_batches`.
  `sys/info` caps carry SOURCE_IMU with the runtime only
  (`service::tests::rt12_info_*`).
- [x] SC8 On the EVKB, the microphone levels rise for a clap or speech,
  and a 1 kHz tone from a phone is the dominant frequency of a 16 kHz PCM
  capture taken over USB or TCP — 2026-11-15, v0.54–v0.60:
  `RtDevice` runs one microphone route (`app/device.rs`, handle 1): the
  WM8960 over LPI2C1 (`wm8960::record_plan` at the route's gain), SAI1
  receiving the codec's right word (`app/sai.rs`: PLL4 786.432 MHz, MCLK
  6.144 MHz, TX the clock master and RX synchronous, eDMA channel 1 into
  a 4096-word DTCM ring, `app/edma.rs`) drained every 5 ms into
  `sensors::mic_route` (`mic_route::tests::sc8_*`: PCM, µ-law and levels
  against a sine and silence, the batch period, a gap dropping the
  partial batch, level blocks realigned). Levels
  (`firmware-imxrt/tests/payloads/mic_levels.wat`, 800-sample blocks at
  16 kHz): quiet RMS 20–40 / peak 50–100; claps peak 16365–28800 (about
  50 dB up), speech RMS 200–580; batches every 250.0 ms, and a 32.5 h
  run published 468183 batches with 0 samples lost, the indices giving
  16000.0000 Hz on the board clock. Tone (`mic_pcm.wat`, 160-sample
  batches; a 1 kHz sine at −6 dBFS from the dev machine's speaker 1 m
  away): over USB CDC (`mwctl monitor --samples | tools/mic_capture.py
  --expect 1000`) a gap-free 10.00 s run, dominant 1000.0 Hz, SNR
  23.8 dB, RMS 454; over Zenoh (`examples/zenoh_board.rs --samples-lines`)
  the longest run 4.63 s, 1000.0 Hz, SNR 26.7 dB. Over Zenoh to this
  Wi-Fi host the stream loses bursts of about 0.7 s (see the gaps below);
  over USB it lost nothing in 32 s of simultaneous capture. `sys/info`
  caps carry SOURCE_MICROPHONE with the runtime.
- [x] FL1 Multi-link bus: requests are answered on their link; a
  publication reaches exactly the links whose filters match; a full link
  queue drops and counts that link's publications without delaying the
  others; `sys/link/sub` and `unsub` change only the asking link —
  `links::tests::fl1_*` (9); on the EVKB 2026-11-13, `mwctl request
  sys/link/sub 'sys/**'` on LPUART1 stopped the payload's `rt16/state`
  there (0 in 2 s) and `sys/link/sub '**'` brought it back (8 in 2 s). The
  Zenoh link takes every non-`sys` publication: in client mode the router
  does not declare its subscribers to the board.
- [x] FL2 ChipIdea USB core: queue head and transfer descriptor encoding,
  the endpoint and setup state decisions, the CDC zero-length-packet rule
  (shared with the RP base), all over the `AtomicU32` DMA memory model —
  `usb::{dma,regs,control,phy}::tests::fl2_*` (37) and
  `usb::tests::fl6_publications_are_dropped_while_the_host_is_away`.
- [x] FL3 ENET and KSZ8081 core: descriptor ring encoding and ownership
  hand-off, the MDIO read and write plans, the PHY reset, auto-negotiation
  and link-status decisions, the RMII clock settings —
  `enet::{clock,mdio,ksz8081,mac,desc}::tests::fl3_*` (34), each register
  value the RAM probe used on the board asserted.
- [x] FL4 `zenoh::wire` builds without `std` and is shared by the host
  backend (every Zenoh test unchanged) and `zenoh_lite` — the pure
  encodings live in the always-built `zenoh_wire` (re-exported as
  `zenoh::wire`, whose tests are unchanged);
  `zenoh_wire::tests::fl4_stream_id_is_fnv1a_over_origin_then_key`,
  `fl4_node_keys_build_and_parse_without_heap`,
  `fl4_attachments_round_trip_in_no_std_module`; `scripts/check-features.sh`
  (ungated module, thumbv6m and thumbv7em builds).
- [x] FL5 On the EVKB, USB and ENET DMA reach the DTCM buffers — ENET
  first from a RAM-loaded probe on 2026-11-13 (descriptor rings and frame
  buffers as `AtomicU32` statics in DTCM, 43 frames received, two sent, no
  bus error), then on 2026-11-14 with the firmware's own drivers in one
  build (`APP_FEATURES=wasm,usb,eth`, v0.51): the USB controller's queue
  heads, transfer descriptors and buffers in DTCM carried the CDC traffic
  of FL6, and the ENET rings carried DHCP and the Zenoh session of FL7
  (driver counters: frames received and sent, `bus errors 0`).
- [x] FL6 On the EVKB, the board enumerates as a high-speed CDC-ACM port
  and `mwctl --port /dev/ttyACM1 info` answers — 2026-11-14, v0.51: it
  enumerates as 1fc9:0094 (`usb-middleware_imxrt-base_<node>-if00`, bulk
  512), `mwctl info` answers over it, and eight rounds of `mwctl monitor`
  on the CDC port (12 publications per 3 s, the payload's 4 Hz) alternating
  with `info` on LPUART1 all answered; uploads over CDC installed (20 KB,
  600 B). With Ethernet up at the same time a 750 KB `fw update` over
  LPUART1 completed (74 s).

  What had stalled the firmware with USB or Ethernet built in (2026-11-13)
  was the PIT time driver (found with J-Link's non-halting PC sampling,
  `DWT_PCSR`, and the reset pin, `r0`/`r1`, since halts and breakpoints had
  disturbed it): at embassy-nxp's 1 MHz PERCLK one PIT register access took
  297 core cycles (33 at 24 MHz), so the driver saturated the core under
  the polled drivers' timers, and its interrupt handler trusted a TFLG read
  that came back stale, returning without clearing the flag forever.
  `firmware-imxrt/vendor/embassy-nxp` (VENDORED.md) runs the PIT at 24 MHz
  with a matching `tick-hz-24_000_000` and re-evaluates the alarm on every
  PIT interrupt. Also fixed on the way: FlexSPI IP commands run with
  interrupts masked (an interrupt between TX FIFO pushes starves the
  HyperBus write), and every erase and program first resets a
  write-buffer abort and clears the HyperFlash's sticky status bits
  (`hyperflash::plan::recover_steps`,
  `rt4_recovery_resets_a_write_buffer_abort_then_clears_the_status`).
- [x] FL7 On the EVKB, the board gets a DHCP address, opens a Zenoh
  session to a router on the LAN, and a host `ZenohTransport` subscribes
  to its IMU channel and queries `@mw/<node>/sys/info` — 2026-11-14, v0.43
  and v0.51: the board took a DHCP lease, connected to the endpoint set
  with `mwctl request sys/zenoh/endpoint tcp/192.168.1.190:7447` (persisted,
  `config::tests::fl7_*`), opened the session, and the host's
  `cargo run --example zenoh_board --features zenoh` (a zenoh 1.10 peer
  listening on TCP) received the payload's `rt16/state` publications with
  the board's sender id and sequences 0..4 without gaps, and its
  `Target::Node` query of `sys/info` answered chip rt1050, node
  310441d265f82484 (`sys/board`: NotFound, the board has no esp-base
  profile). The IMU channel itself (`imu/raw`) followed with SC7.
- [x] ZN1 `zenoh_lite` codec: every message of the subset encodes and
  decodes (variable-length integers, extensions skipped when unknown and
  refused when mandatory), byte-identical to the `zenoh` 1.10 codec for
  the same messages (host test against `zenoh-codec` =1.10.1) —
  `zenoh_lite::codec::transport::tests::zn1_transport_messages_are_byte_identical_to_zenoh_codec`,
  `zenoh_lite::codec::network::tests::zn1_network_messages_are_byte_identical_to_zenoh_codec`,
  `zenoh_lite::codec::tests::zn1_zints_round_trip_at_every_length_boundary`,
  `zn1_unknown_extensions_skip_and_mandatory_ones_refuse`, and the
  truncation, batch-limit and OAM tests in `codec::{transport,network}::tests`.
  Fragmentation, QoS priorities, compression, auth and peer mode are not
  in the subset (oversized messages are refused, fragments dropped).
- [x] ZN2 Session state machine: handshake, lease and keep-alive timing,
  sequence numbers, close and reconnect with bounded backoff, every
  malformed or out-of-order input refused without panicking —
  `zenoh_lite::session::tests::*` (handshake with the cookie, keep-alive
  and lease on the clock, per-channel sequence numbers and wrap,
  out-of-order frames refused, timeout and backoff bounds, close until
  restart, `zn2_random_and_mutated_batches_never_panic` over 20 000
  rounds); `zenoh_lite::tables::tests::*`;
  `zenoh_lite::client::tests::zn2_client_opens_redeclares_answers_interests_and_resolves_router_ids`
  (a scripted router: a real zenoh peer never sends a client an Interest
  or a key-expression declaration).
- [x] ZN3 Interop on the host: `zenoh_lite` over a TCP socket to a real
  `zenoh` 1.10 session (router or peer listener): a `ZenohTransport`
  subscriber receives its publications with their attachments and gaps,
  its queryable answers `get`s, and it receives a Zenoh publisher's
  samples on the keys it declared — `tests/zenoh_lite.rs`:
  `zn3_host_subscriber_receives_lite_publications_with_attachments_and_gaps`,
  `zn3_lite_queryable_answers_host_gets`,
  `zn3_lite_receives_host_publications_on_declared_keys`,
  `zn3_lite_requests_reach_a_host_responder`,
  `zn3_keep_alives_hold_a_short_lease_while_idle`.
- [x] ZN4 Management over Zenoh: only `sys/info` and `sys/trust/info`
  answer on an unclaimed board; after the claim, a request that changes
  the board needs a signature by the pinned key; a refused request leaves
  the board unchanged — `zenoh_mgmt::tests::zn4_*` (against the real
  service on the RAM flash: state, flash log, image and `sys/fw/info`
  unchanged after every refusal; signed start/stop admitted once, its
  counter persisted by `Service::accept_control` and refused on replay
  across reboots; `sys/zenoh/endpoint` never over Zenoh). On the board
  (2026-11-15, v0.57): `examples/zenoh_board.rs --stop rt-key.pem
  02:d2:65:f8:24:84` sent an unsigned `sys/payload/stop` (`Denied`), a
  signed one (accepted, the payload stopped) and the same signed body
  again (`Denied`: counter not above the last).

- [x] ZN5 Signed updates over Zenoh (the ESP-NOW rules on the network):
  on a claimed board `sys/loader/begin|chunk` stage beside the running
  payload and the owner's commit must be signed (unsigned: `Denied`, the
  transfer ends); `sys/fw/begin|chunk|commit` reach the A/B updater, whose
  commit needs the firmware signature; `sys/payload/start|stop` and
  `sys/fw/reboot|confirm|abort` need a signed control request for the
  board's Ethernet MAC whose counter is persisted before it acts. One
  payload and one firmware transfer at a time, owned by the requester
  whose `begin` started it (`Service::set_origin`: the serial links are
  one requester, Zenoh another); another's `chunk` or `commit` is
  `InvalidRequest` without touching the transfer. The board declares one
  per-node queryable for every system key (`@mw/node/<id>/sys/**`,
  `zenoh_lite` `declare_node_prefix_queryable`) besides its six broadcast
  ones, seven declarations in all. mwctl (feature `zenoh`) sends any
  command to one board with `--zenoh <ENDPOINT>` or `--zenoh-listen
  <ENDPOINT>` and `--node <ID>`, signing controls with a fresh counter
  each (also every confirm retry), and after a firmware reboot waits for
  the board on trial and confirms it — `zenoh_mgmt::tests::zn5_*`
  (staged upload: unsigned, other key, used version and tampered chunk
  refused with the payload still running, signed activated and surviving
  a reboot; transfer ownership both ways; a firmware update with unsigned,
  other-key and wrong-slot commits refused, a serial commit refused on a
  Zenoh transfer, the signed reboot resetting into B, the replayed reboot
  refused, the trial confirmed only by a signed confirm, a reboot
  signature never a confirm; a signed abort), the ZN4 tests with the new
  table, `zenoh_lite::tables::tests::zn5_one_node_prefix_queryable_answers_every_key_under_it`,
  `tests/zenoh_lite.rs`
  `zn5_one_node_prefix_queryable_answers_every_per_node_key_under_it`
  (against zenoh 1.10), mwctl `cli::tests::zenoh_routes_need_a_node_and_keys_for_what_changes_the_board`,
  `zlink::tests::node_ids_and_rt_targets`. On the board: pending (TK6).

  Payload subscriptions over Zenoh (2026-11-15, v0.57): the board
  declares a subscriber for each of the running payload's subscription
  keys (`Bus::set_subscriptions`, refreshed by the controller every
  loop and cleared when the payload ends; `app/zenoh.rs`
  `follow_subscriptions`; `zenoh_mgmt::tests::gap_payload_subscriptions_become_zenoh_declarations`)
  and undeclares them when they go (`zenoh_lite`
  `undeclare_subscriber`,
  `client::tests::zn2_client_undeclares_a_subscriber_and_then_drops_its_samples`);
  a new session declares them again. With the echo template running, a
  host put on `app/echo/in` reached the payload and its answer on
  `app/echo/out` came back over Zenoh; stopping it logged one
  undeclared, a reconnect one declared.

#### Known gaps (2026-11-15)

- **Zenoh PCM to a Wi-Fi host loses bursts.** A 16 kHz PCM route (100
  batches/s, about 40 KB/s) reached `zenoh_board` over Ethernet → Wi-Fi
  with 0.7 s holes: 28 % lost with the original 8-deep link queue and
  2 KiB TCP send buffer, about 2 bursts per 35 s after raising them (32
  publications per link, 32 KiB, ENET 8 RX / 4 TX descriptors). The
  same batches over USB had no gap, so the board drains the route; the
  fixed burst size points at TCP retransmission stalls on the Wi-Fi
  side. Not pursued further: a wired host, or the levels/µ-law modes
  (a tenth of the rate), avoid it.
- **SWD stopped answering** (2026-11-15) while the firmware runs and
  right after a reset, with J-Link and probe-rs (it hangs at "Connecting
  to target via SWD"); a board power cycle with v0.58 did not clear it,
  nor did going back to the session-start firmware (v0.59 = `17fabde`)
  with only the probe power-cycled, so whether the firmware is the cause
  is open. Updates over USB work throughout. `tools/flash.py`'s new
  post-reset check (VTOR must point into SDRAM, else a second WDOG1
  reset; `--reset` alone) is therefore not yet run on the board.
  Still so on 2026-11-16 (v0.60 running, a JLinkExe nRESET pulse did not
  help). It blocks the move to the TPM release key: the board is claimed
  by an earlier Ed25519 key whose seed file was not at hand, so 0.61
  (P-256, ZN5; built, `imxrt-base-0.61.slot`) cannot be signed for it,
  and erasing its trust region needs SWD (`tools/flash.py --erase
  0xC0000:0x80000 ...`). With either the seed or SWD back: erase or sign,
  `fw update` 0.61 over USB, `trust claim --pkcs11 mw-release`, then the
  TK6 / ZN5 checks over USB, LPUART and Zenoh (`mwctl --features zenoh
  --zenoh-listen tcp/0.0.0.0:7447 --node 310441d265f82484 ...`).
- **SPI** (LPSPI1, routed on the board map, RT10) is not offered to
  payloads: `spi_*` answer `Unsupported` (`app/device.rs` table).
- **USB `fw update`** used to fail with a broken pipe when the CDC port
  vanished at the reboot; mwctl now counts that as the reboot
  (`Error::is_port_lost`, `fw::tests::rt15_a_usb_port_that_vanishes_with_the_reboot_is_a_reboot`)
  and reconnects and confirms: one `mwctl fw update` over USB took 16 s
  on the board (v0.58).

### Host tool (`tools/mwctl`)

`mwctl --port <PATH> info|upload|start|stop|monitor|reset` drives a device
over one named serial port, synchronously, with the same pure frame and
loader code as the firmware. With `--espnow <MAC>` the port is the
USB↔ESP-NOW bridge and the request reaches that device over the air (see
"Over-the-air payload update"). It never enumerates ports. It opens the port
without resetting the board (verified on the CH340 board: no boot output on
open).

- [x] H1 (was T1 before 0.4, renamed so T* names the trust requirements)
  Protocol logic is tested against an in-memory device running the
  real splitter and loader —
  `device::tests::info_decodes_a_protocol_only_esp8266`, `upload_happy_path_installs_reports_progress_and_starts`, `dropped_chunk_reply_is_retried_and_the_device_deduplicates`, `dropped_request_and_late_reply_are_handled`, `exhausted_retries_time_out`, `corrupt_chunk_makes_commit_fail_on_the_device`, `start_without_runtime_is_a_clear_error`, `oversized_image_is_refused_at_begin`, `boot_garbage_before_the_first_reply_needs_no_retry`; `link::tests::garbage_without_delimiter_before_a_frame_is_skipped`, `garbage_with_delimiters_is_noise_and_frames_still_decode`; `plan::tests::*`, `cli::tests::*`.
- [ ] H2 A request always ends within its attempts' timeouts, whatever
  the device does: the serial transport writes without `flush`
  (serialport's is `tcdrain`, which waits with no timeout until the
  device has taken every byte, so a device that stops reading its
  USB-Serial-JTAG port blocked mwctl indefinitely), and a refused
  `start` keeps listening 2 s for the device's explanation on `sys/log`
  before reporting the error. Shell code (`tools/mwctl/src/port.rs`,
  `main.rs`); to be verified on hardware.
- [x] H3 `mwctl monitor` prints `sys/log` lines with control characters
  escaped (`\u{1b}`, `\r`, ...), never passed to the terminal, as
  `[pub]` lines already did by switching to hex; printable Unicode is
  kept — `report::tests::events_are_one_readable_line`.
- [x] H4 `mwctl scout [--seconds N]` (feature `zenoh`; `just discover lan`)
  lists the middleware nodes on the local network in one table: a Zenoh
  multicast scout (`224.0.0.224:7446`) for N s [default 1, a whole number;
  the waits that follow are in JC10: a default scan ends within 2.6 s,
  `scout::tests::h4_a_default_scan_ends_within_five_seconds`], then each
  scouted router's and peer's sessions from its admin space (`@/*/router`,
  `@/*/peer`), which is where clients such as the RT1050 appear, then one
  query on `@mw/node/*/sys/info` for every node's chip, firmware and
  payload status. An answer is put on the session whose Zenoh id hashes to
  its node id (`zenoh::sender_id_of`, the same in `zenoh_lite`). It needs
  no `--port` and connects only to what the scout found. Not seen: ESP-NOW
  nodes (a gateway's `peers` lists them), sessions behind no scouted
  router, other subnets, and mw-posix-node's `sys/info`, which it does not
  serve over Zenoh yet (only through `gw/sys`, MS6) —
  `scout::tests::h4_node_ids_come_from_sys_info_reply_keys`, `h4_admin_sessions_are_parsed_and_junk_is_skipped`, `h4_merge_joins_by_zenoh_id_and_leaves_out_the_scanner`, `h4_answers_are_attributed_by_node_id`, `h4_the_table_is_aligned_and_says_when_nothing_was_found`, `scout::shell::tests::h4_connects_to_routers_and_peers_over_tcp_only`; `cli::tests::h4_scout_needs_no_link_and_takes_only_seconds`. Run 2026-11-19 against a zenohd on loopback: it listed the router, a mw-posix-node's two sessions (peer and client, via the router) and a stub `@mw/node/<id>/sys/info` queryable; on this LAN it found no Zenoh session.

### Web site (`web/`)

- [ ] U1 Flashes the base firmware from Chrome over Web Serial with
  esptool-js, detecting the chip and picking the matching image.
  Partial: manifest parsing and chip mapping, including `ESP8266` →
  `esp8266`, are tested (`web/test/manifest.test.ts`: "maps esptool-js chip
  names to manifest keys"); the esptool-js flash needs a manual run in
  Chrome against the ESP8266 board.
- [x] U2 Connects to the base firmware, shows device info, log and published
  messages, and publishes to the device —
  `web/test/upload.test.ts`: "reads sys/info after a boot banner and shows the banner as console text", "delivers device publications and sends host publications", "releases both stream locks on close"; `web/test/ports.test.ts` (mocked serial streams; not run against a real port).
- [x] U3 Uploads a `.wasm` payload with the loader protocol, with progress,
  then starts it —
  `web/test/upload.test.ts` upload flow against a fake device running the real Rust loader: in-order chunks + CRC + activate + start, lost request retried, lost response retried, refused step, over capacity, silent device; `loader::tests::resent_last_chunk_is_acknowledged_without_rewriting`.
- [x] U4 The browser uses the Rust protocol implementation compiled to WASM
  (`protocol-wasm`), not a second implementation —
  `protocol-wasm` `decoder::tests::*`, `encode::tests::*`, `loader::tests::*`; `web/test/protocol.test.ts` exercises the wasm-pack output, including ABI constants matching `wasm_abi`.
- [x] U5 In-browser editor for WAT and AssemblyScript that compiles to
  `.wasm` locally —
  `web/test/editor.test.ts` (WAT via wabt, AssemblyScript via asc without `env.abort`, error reporting, ABI pre-check); compiled in headless Chrome on localhost.
- [x] U6 In-browser simulator runs the payload with the same runtime as the
  device (wasm-host compiled to WASM), with virtual GPIO and message log —
  `protocol-wasm` `simulator::tests::simulator_runs_payload_with_virtual_gpio_and_messages`, `simulator_reports_rejection_and_traps`; `web/test/editor.test.ts` runs the blink/echo templates (WAT and AssemblyScript) in wasm-host compiled to WASM.
- [x] U7 Automated tests cover the protocol bindings and the upload flow
  against a mocked serial port —
  `npm test` in `web/` (123 tests; `web/check.sh` runs it and the build) and `cargo test -p protocol-wasm` (17 tests).
- [x] U8 The manifest carries each image's `wasm` flag (absent means `true`)
  and the UI marks protocol-only images; the device page disables "start
  after upload" and Start for `+no-wasm` firmware —
  `web/test/manifest.test.ts`: "parses the wasm runtime flag, defaulting to true when absent"; `web/test/upload.test.ts`: "recognises protocol-only firmware by its +no-wasm version suffix".
- [x] U9 A Blocks tab (Blockly) generates one AssemblyScript payload that
  imports only the `mw` functions its blocks use, exports `init`, `tick`,
  `mw_alloc` + `on_message` and `on_irq` only when needed, never allocates
  (fixed 512-byte receive and transmit buffers, integer-only values,
  loops with constant bounds) and shows the code read-only —
  `web/test/blocks.generator.test.ts`: golden files `web/test/fixtures/blocks/*.as` ("blink", "echo", "chase", "logic", "irq" ... "matches ... and compiles"), "imports only what the blocks use and exports only the handlers needed", "uses fixed buffers and never allocates", "rejects unbounded and non-constant loops".
- [x] U10 Blocks compiles with the editor's asc options, runs `checkAbi`,
  simulates in wasm-host and hands the module to the Device tab for upload;
  every example workspace (blink, echo, badge LED chase) compiles and passes
  the ABI check —
  `web/test/blocks.build.test.ts`: "example ... compiles and passes checkAbi", "every 500 ms toggle pin toggles GPIO", "on message -> publish echoes text and numbers", "on pin edge runs on the configured edge and timers fire on_irq".
- [x] U11 Board profiles: `esp-base` (GPIO, timers, pin interrupts) and
  `badge` (conagotchi: `set LEDs` on `badge/leds`, `show text` on
  `badge/text` at most 256 bytes, `pet mode` on `badge/pet`, `on button`
  from `badge/buttons`; no GPIO or timers). Unsupported blocks are disabled.
  Badge payloads get 16 KiB of 1-byte-page memory by rewriting asc's memory
  section, because asc has no page-size option —
  `web/test/blocks.build.test.ts`: "the badge profile publishes on badge/leds from a byte-paged module", "rewrites the memory section to min = max = 16384 bytes with page size 2^0", "detects memory.size and memory.grow, which assume 64 KiB pages", "show text cuts badge text to 256 bytes on a character boundary"; `web/test/blocks.generator.test.ts`: "supports GPIO and timers on esp-base and the badge blocks only on the badge", "shows unsupported blocks disabled in the toolbox", "skips disabled blocks and reports blocks the profile does not support". Not yet run on badge hardware.
- [x] U12 The Blocks workspace persists in localStorage and survives storage
  errors; it exports and imports as JSON —
  `web/test/blocks.storage.test.ts`: "saves and restores the workspace with its profile", "survives storage that throws, is missing or holds garbage", "round-trips the export format and imports bare Blockly workspaces", "rejects files that are not workspaces".
- [x] U13 The browser signs payload commits with Ed25519 (WebCrypto) over
  `"mw-payload-v1\0" || len u32 LE || version u32 LE || sha256(image)`; the
  commit body is `[version u32 LE][signature 64]`, the version is wall-clock
  seconds, bumped to `min_version + 1` with a warning when not ahead; the
  `sys/trust/info` and `sys/trust/claim` bodies are built and parsed by pure,
  unit-tested functions; wire code 5 surfaces as a `Denied` error that says
  how to re-key —
  `web/test/trust.test.ts`: "reproduces the message, signature and commit body of the shared vector" (`web/test/fixtures/trust-vector.json`, shared with the device side), "builds the message from its parts", "encodes and splits the commit body", "encodes the claim body as the raw public key", "fingerprints a key as the first 8 bytes of its SHA-256", "parses the three states, with the key present iff claimed", "round-trips through the encoder", "rejects short bodies, unknown states and a key that disagrees with the state", "relates the device key to this browser's key and decides the upload", "uses wall-clock seconds as the version, bumping past min_version when behind".
- [x] U14 Key custody: the signing key is generated in the browser and
  stored in IndexedDB as a non-extractable CryptoKey; the private key leaves
  the browser only as the backup file made at creation (PKCS#8 under
  AES-256-GCM, key from PBKDF2-SHA-256 with ≥ 600 000 iterations, random
  salt and IV recorded in the file, the public key as GCM additional data),
  which restores with the passphrase; storage failures surface as readable
  errors; the Device tab shows both fingerprints (first 8 bytes of SHA-256
  of the public key) —
  `web/test/trust.test.ts`: "backs up a new key and restores it with the passphrase", "rejects the wrong passphrase and a tampered file", "enforces passphrase length, the iteration floor and the file format", "keeps the non-extractable key, its public key and the backup", "reports unavailable or failing IndexedDB as a KeyStorageError". The Trust panel and its dialogs are not covered by automated tests.
- [x] U15 Uploads read `sys/trust/info` first: signed when the device pins
  this browser's key, unsigned after a confirmation when it is unclaimed,
  unsigned with a note when the firmware answers NotFound (predates trust),
  and refused before sending anything when the device pins another key;
  claim is offered when unclaimed or in the re-key window —
  `web/test/trustUpload.test.ts` against a fake device modelling the trust contract in TypeScript in front of the Rust loader: "uploads unsigned to an unclaimed device after asking", "sends nothing when the unsigned upload is declined", "uploads unsigned to firmware without sys/trust and says why", "claims an unclaimed device and denies a second claim", "signs the commit for a device that pins this key, and the device accepts it", "a commit signed by another key is Denied and the old image stays active", "a replayed version is Denied; a clock behind the device bumps past min_version", "re-keys only while the window opened by holding BOOT is open".
- [x] U16 (0.6) The flasher reads both manifest formats: the ESP Web Tools
  shape (`builds[].chipFamily`, exactly one `parts` entry, plus `wasm` and
  `bsp`) and the older `{version, images}` map, to the same images —
  `web/test/manifest.test.ts`: "U16: parses the ESP Web Tools manifest to the same images, with the BSP", "parses the wasm runtime flag, defaulting to true when absent".

- [x] U16 First run: a Start tab, opened when no tab is saved, says what the
  site does and what a payload is, runs the Blink example in the Blocks
  simulator in one click (asking before it replaces different blocks), and
  gives per-board steps: ESP32, ESP32-S3, ESP32-C3 and ESP8266 flash from
  the Flash tab; Pico and Pico 2 take the rp-base UF2 in BOOTSEL mode;
  protocol-only boards (ESP32-C3, ESP8266, Pico) are marked as storing
  payloads without running them, matching the manifest's `wasm` flags —
  `web/test/onboarding.test.ts`: "covers every bundled ESP image with the manifest's runtime flag", "installs the Picos from UF2, with only the Pico 2 running payloads", "gives every board install, connect and payload steps that point at real tabs", "sends ESP boards to the Flash tab and Picos to BOOTSEL and the UF2", "says protocol-only boards store payloads without running them", "opens Start without a valid saved tab and the saved tab otherwise", "tries an example that exists", "asks before replacing blocks that differ from the example, not otherwise". The click-to-blink path was checked in headless Chrome (about 1.5 s on localhost); the page itself has no DOM test.
- [x] U17 Nothing replaces the payload silently: the Examples menu and
  Import JSON, like the Start tab's "Try it", load at once only when the
  payload has no blocks and no pins or generates the same code, and
  otherwise ask first; cancelling keeps everything and returns the menu to
  its placeholder. A file that is not a payload is reported and changes
  nothing, and an unrelated JSON object, which parses as an empty
  workspace, also asks. Examples add the pins they name by label and never
  change or remove a pin the user chose —
  `web/test/blocks.replace.test.ts`: "asks before any example replaces a different one, never for itself", "adds the pins an example needs from the board, keeping the user's", "reports a file that is not a payload and loads nothing", "asks before an unrelated JSON object, which parses as an empty workspace, wipes work", "loads straight away over an empty payload", "asks before an import replaces different blocks or pins", "re-importing an export of the same payload does not ask", "a bare workspace keeps the current board and pins; a legacy export brings its profile". The menu's confirm, cancel and replace path was driven in headless Chrome; there is no DOM test.
- [ ] U18 The site works on a 390 px phone: no tab scrolls sideways, the
  Examples menu fits its row, the generated-code line numbers stay level
  with their lines, and the Blockly toolbox is slimmer below 600 px and can
  be hidden ("Hide categories"); the Blocks build output is announced to
  screen readers (`aria-live`). Verified by headless Chrome measurements
  and screenshots only (every tab at 390×844 and 1280×800 has a page
  `scrollWidth` no wider than the viewport; gutter and line tops match
  once the editor has been on screen), not by a test, so it stays
  unchecked.
- [x] U19 Pico users install rp-base without a toolchain: the firmware
  manifest may list `uf2.rp2040` and `uf2.rp2350` (file, SHA-256, size,
  version, UF2 family id, factory flag, `wasm` flag), validated strictly:
  only those two chips, family `rp2040` for the Pico and, for the Pico 2,
  only the factory image (partition table plus slot A, family `absolute`;
  the `rp2350-arm-s` update image is for `mwctl fw update` and is
  refused), lower-case 64-digit SHA-256, a size in whole 512-byte blocks.
  `firmware/build-images.sh rp2040 rp2350` builds the UF2s with
  `firmware-rp/build.sh`, copies them next to the ESP images and writes
  those entries; like the ESP images they are build output, not
  committed, and the committed manifest has none. For a listed chip the
  Start tab's install step offers "Download UF2" with the file name, size,
  version and SHA-256, then the BOOTSEL and drag-onto-drive steps (RPI-RP2,
  RP2350); otherwise it says how to build the file. The Pico 2 step says
  the factory image writes the A/B partition table, so it is for the first
  install, and that later updates go over USB with `mwctl fw update`. The
  page saves a download only after checking its UF2 magic, size, family and
  SHA-256 against the manifest, and says this catches a corrupted or
  outdated file and is not a signature —
  `web/test/manifest.test.ts`: "parses what firmware/build-images.sh rp2040 rp2350 writes" (`web/test/fixtures/manifest-uf2.json`, that script's output), "treats an absent uf2 section as none, as in the committed manifest", "rejects an unknown chip and a non-object section", "rejects a wrong family, including an entry filed under the other chip", "lists only the RP2350 factory image, not the mwctl update image", "rejects a missing or malformed sha256, size, version, wasm flag or file name"; `web/test/uf2.test.ts`: "accepts the file the manifest names, with WebCrypto's SHA-256", "refuses a truncated or padded download", "refuses a file whose SHA-256 differs from the manifest", "refuses something that is not a UF2, such as the index.html a server answers for a missing file", "refuses a UF2 of another family, such as the RP2350 update image", "formats sizes for people"; `web/test/onboarding.test.ts`: "sends ESP boards to the Flash tab and, without a UF2 in the manifest, Picos to the build hint", "offers the manifest's UF2 for each Pico with file name, size and version", "says what the download check proves and what it does not", "follows the download with BOOTSEL onto the board's drive, then drag the file, in order", "tells Pico 2 users the factory image sets up A/B and later updates use mwctl fw update", "falls back to the build hint for a chip the manifest has no UF2 for", "marks commands and file names as code spans".
- [ ] U20 The Start tab's "Download UF2" saves a file that installs by
  BOOTSEL drag-and-drop: on a Pico it boots rp-base, and on a Pico 2
  without a partition table it writes the A/B table and boots slot A
  (`mwctl fw info`: running A, slot A bought). Only partly verified, so
  unchecked: the button's fetch-check-save path has no DOM test (in
  headless Chrome against `vite preview` at 1280×800 and 390×844 both
  files saved with the manifest's SHA-256, a wrong SHA-256 and a missing
  file were refused without saving, and the Start tab kept a page
  `scrollWidth` no wider than the viewport); `picotool info -a` on the
  factory UF2 shows the partition table; no file was dragged onto real
  hardware.
- [x] U21 One payload model (IR) behind every editor view: a versioned
  JSON document (`web/src/model/payload.ts`, format `middleware-payload`,
  version 1) holding the board, the pin table (rows: label, pin, function,
  bus, pull, initial level, note; one setting per bus in use), the logic
  sources (version 1: exactly one Blockly workspace) and the state
  machines (empty in version 1). Its shape check is strict: an unknown
  field, a wrong type, a pin outside 0..63, an unknown board, function or
  logic kind, non-empty machines or a newer version is an error naming the
  place. The Blocks tab stores, exports and imports the model; a legacy
  Blocks export or save and a bare Blockly workspace migrate to it with
  the same workspace, the board their profile implies and no pins, so the
  generated code is byte-for-byte unchanged (the legacy save is left in
  place) — `web/test/model.test.ts`: "round-trips through JSON unchanged", "rejects unknown shapes instead of dropping them", "migrates a legacy Blocks export and a bare workspace losslessly", "maps every target to a profile and a pin-rule chip"; `web/test/blocks.storage.test.ts`: "saves and restores the model with its board and pins", "survives storage that throws, is missing or holds garbage", "migrates every legacy save losslessly: same workspace, same profile, same generated code".
- [x] U22 The pin rules are the firmwares' own: the `board-pins` crate
  (no_std, no dependencies) holds the pin maps of the Pico / Pico 2,
  ESP32 (ESP32-CAM), ESP32-S3, ESP32-C3 and ESP8266 (existing, reserved
  with a reason, input-only, ADC, board-wired I2C buses, PWM outputs, SPI
  routing), the RP2040 / RP2350 F1 / F3 function tables and the SPI pin
  resolution; esp-base and rp-base build their `Profile`s on it with
  unchanged results, and protocol-wasm exposes it to the page as
  `boardPins(chip)` and `checkPins(chip, rows, buses)`, which also applies
  the ABI's `i2c_open` / `spi_open` argument rules. The page restates no
  pin rule — `board-pins` unit tests (`cargo test -p board-pins`): "check_follows_exists_reserved_input_only", "every_held_pin_has_a_reason", "adc_pwm_and_i2c_maps", "board_wired_pins_are_payload_pins", "rp_pins_resolve_onto_one_block", "esp_pins_need_only_the_direction", "function_tables_match_the_datasheets"; the unchanged firmware tests (`firmware-rp` "v8_pins_follow_the_pico_board_map", "v8_adc_reads_gpio_26_to_28", "v16_i2c_buses_map_to_the_pico_default_pins", "v15_spi_pins_resolve_onto_one_block_on_both_chips", new "gpio_count_matches_the_pin_map"; `firmware` chip tests); `web/test/pins.test.ts`: "a complete Pico 2 table is clean; the board map comes from Rust".
- [x] U23 The pin table is checked live, per row and per table, in plain
  language with one-click fixes where obvious: missing, malformed or
  duplicate labels (case ignored), duplicate pins, a pin the chip lacks, a
  reserved pin (with what the board uses it for), an output on an
  input-only pin, an ADC or PWM row off the board's analog or PWM pins, an
  I2C row off its bus's board-wired pin or on an unwired bus, an SPI pin
  without the signal or on the other controller than SCK, an incomplete
  I2C pair or SPI bus, and bus clocks or modes outside the ABI's ranges;
  any problem stops Compile before code is built —
  `web/protocol-wasm/src/pins.rs` tests (`cargo test -p protocol-wasm pins`): "a_valid_pico_table_has_no_issues", "labels_must_be_present_valid_and_unique", "duplicate_pins_flag_both_rows", "reserved_input_only_and_missing_pins_say_why", "adc_and_pwm_follow_the_board_map", "i2c_pins_are_fixed_by_the_board_and_come_in_pairs", "spi_pins_must_have_the_signal_and_share_a_controller", "spi_bus_must_be_complete_and_configured", "unknown_functions_are_reported"; `web/test/pins.test.ts`: "reports duplicate pins and labels, reserved and incapable pins in plain language", "checks SPI controllers and incomplete buses, with fixes", "checks the bus settings against the ABI ranges"; `web/test/blocks.pins.test.ts`: "a table with problems stops the build before compiling".
- [x] U24 Boards seed and re-check the table: each board's default table
  (LED: GPIO 25 on the Picos, the flash LED GPIO 4 on the ESP32-CAM, a
  named free header pin elsewhere) passes its own pin rules; picking a
  board on the Start tab or in Blocks replaces a table that is empty or
  still the old board's defaults and otherwise keeps it and re-checks it
  against the new board, with fixes — `web/test/onboarding.test.ts`: "names the Blink pin per board, and every board's default pin passes its pin rules (Rust checkPins)"; `web/test/pins.test.ts`: "switching boards re-checks the same table, with the board's fixes", "seeds a board's defaults only over an empty or untouched table", "keeps one setting per bus in use", "renames labels in pin blocks and lists the labels used".
- [x] U25 The pin table generates code and blocks name pins by label: one
  `const PIN_<label>: i32` per row with a pin and, in `init`, `gpio_output`
  plus the initial level, `gpio_input` with its pull (left to an edge
  handler that configures the pin), `i2c_open(bus, hz)` per complete I2C
  bus and `spi_open(0, sck, mosi, miso, cs, khz, mode)`; `write`, `toggle`,
  `read` and `on ... edge` blocks name a label and require a row of the
  right function; the numeric-pin blocks still work and an empty table
  changes nothing; the table plus the Blink example compiles with asc and
  blinks the label's pin in the simulator — `web/test/blocks.pins.test.ts`: "emits the pin constants and the init setup from the table", "label blocks use the constants and check the row's function", "an empty table changes nothing (numeric pin blocks keep working)", "blinks the LED label on GPIO 25 (pico2)", "blinks the LED label on GPIO 4 (esp32)"; `web/test/blocks.generator.test.ts`: "blink (esp-base) matches test/fixtures/blocks/blink.as and compiles"; `web/test/blocks.build.test.ts`: `example "blink" compiles and passes checkAbi (esp-base)`.
- [ ] U26 The Pins view is a keyboard-editable table that fits a phone:
  a `<table>` with column headers and a labelled control in every cell,
  Tab across, Ctrl+arrow keys between cells, Up / Down between rows in
  text cells, focus and caret kept while typing, problems shown under
  their row and linked with `aria-describedby`, invalid controls marked
  `aria-invalid`, and the table scrolling inside its container so no page
  scrolls sideways at 390 px. Verified in headless Chrome only (at
  1280×900 and 390×844: page `scrollWidth` equal to the viewport with the
  table scrolling 356 of 1014 px on the phone; Ctrl+Right, Ctrl+Down and
  Down moved focus as described; every control labelled; typing kept the
  caret), not by a DOM test, so it stays unchecked.
- [x] U27 State machines are part of the payload model: version 2 adds
  `machines` (at most 4), each with an identifier, a free-text name, an
  initial state, states (name, note, up to 4 entry actions), events (name,
  note) and transition rows (state, event, an optional guard, next state,
  up to 4 actions). Guards are a closed i32 grammar of depth at most 4
  (digital pin read by label, constant, comparison, and / or / not) and
  actions a closed set (write or toggle a pin by label, publish constant
  text, log, raise an event of the same machine). The shape check is
  strict like version 1's, and a version-1 file parses to the same model
  as version 2 with no machines and byte-for-byte the same generated
  code — `web/test/model.test.ts`: "round-trips state machines and copies them", "migrates a version-1 model to version 2 losslessly (no machines, same code)", "rejects unknown shapes instead of dropping them"; `web/test/machines.model.test.ts`: "renaming a state or event renames every reference", "removing a state or event drops what depends on it", "the simple form round-trips through Expr within the depth limit", "lists and renames state and event references".
- [x] U28 State machine tables are checked in Rust by a no_std, no-heap
  crate (`state-table`, also built for `thumbv6m-none-eabi`) through
  protocol-wasm `checkMachines`, in plain language with one-click fixes:
  identifiers and case-insensitive uniqueness of machine ids, state and
  event names; the initial state, every row's state, event and next state
  existing; at most one unguarded row per state and event (an always-true
  guard counts as one); guards in one cell that can both be true, with a
  pin assignment that shows it (decided exactly by trying every 0/1
  combination of up to 12 pins); guard pins that exist and are digital;
  write and toggle on GPIO outputs; publish keys by the middleware key
  rule and not under `sys/`; raise naming an event of the machine; at most
  16 states, 16 events, 64 rows and 4 actions. Unreachable states, events
  no row handles and never-true guards are warnings and do not stop
  Compile; errors do (stage "states") — `cargo test -p state-table`: "a_valid_machine_has_no_issues", "machine_ids_must_be_identifiers_unique_ignoring_case", "state_and_event_names_must_be_identifiers_unique_ignoring_case", "initial_must_name_a_state_with_a_fix_to_the_first", "rows_must_name_known_states_and_events_with_add_fixes", "a_cell_has_at_most_one_unguarded_row", "an_always_true_guard_counts_as_the_unguarded_row", "overlapping_guards_report_a_witness_assignment", "exclusive_guards_in_one_cell_do_not_overlap", "overlap_above_twelve_pins_is_a_warning_not_checked", "guard_pins_must_exist_and_be_digital", "guards_deeper_than_four_or_malformed_are_errors", "write_and_toggle_need_an_output_pin", "publish_keys_follow_the_key_rule_and_avoid_sys", "raise_must_name_an_event_of_the_same_machine", "oversized_machines_report_the_size_and_skip_the_rest", "unreachable_states_are_warnings", "events_no_row_handles_are_dead_warnings", "a_guard_that_is_never_true_is_a_warning"; `cargo test -p protocol-wasm machines`: "cell_messages_name_the_earlier_row", "unknown_state_and_event_messages_offer_to_add_them", "flatten_cuts_deep_expressions_at_one_past_the_limit"; `web/test/machines.check.test.ts`: "a valid machine has no issues", "overlapping guards name the earlier row and a witness assignment", "warns about never-true guards, unreachable states and dead events", "a machine with 17 states reports its size and nothing else"; `web/test/blocks.machines.test.ts`: "stops the build at stage states on a machine error and never on a warning".
- [x] U29 Machines generate bounded i32 code: per machine `SM<k>_<state>`
  and `EV<k>_<event>` constants and a state global; per event one
  function with a single `switch` over the states that handle it, guarded
  rows as `if` / `else if` in table order and the unguarded row as the
  last `else`; on a change of state the new state is set, logged
  (`sm <id>: <from> -> <to> on <event>`) and entered (entry actions, then
  "when <state> is entered" blocks); a self-transition runs only its
  actions; `init` logs and enters each initial state after the pin setup.
  No loops and no allocation; a machine no block names still compiles;
  "raise", "is current?" and "when ... is entered" blocks name
  `<machine>.<event or state>` and an unknown one is an error on the
  block — `web/test/blocks.machines.test.ts`: "emits SM/EV constants per machine, its state and pending globals, and one shared smBusy", "dispatches each event with one switch over the states that have rows for it", "turns guarded rows into if / else if in table order with the unguarded row as the final else, and compiles", "on a change of state sets the state, logs the move and enters the next state (entry actions, then on-enter blocks); a self-transition only runs its actions", "init runs the machines after the pin setup, subscriptions and tick, and before the on-init stacks", "generates byte-identical code without machines", "compiles a machine that no block references (dead but valid)", "reports raise, is-current and on-enter blocks naming an unknown machine, state or event on the block", "reports an invalid table as errors naming the machine and row, leaves the bad parts out and still emits valid code"; `cargo test -p state-table step`: "step_fires_the_first_true_guarded_row_before_the_default", "step_uses_the_first_unguarded_row_and_skips_rows_naming_nothing".
- [x] U30 Raised events are bounded: a raise while any machine is
  stepping (from a table, a block or a flow) is queued, at most one per machine (a second is dropped and
  logged), the queue is drained once in machine order after the outermost
  step, and a raise during the drain is dropped and logged, so one
  external raise runs at most 1 + (number of machines) steps —
  `cargo test -p state-table step`: "raise_queue_holds_one_pending_event_per_machine", "dispatch_while_stepping_queues_instead_of_running", "dispatch_drains_pending_raises_once_in_machine_order", "dispatch_runs_at_most_one_plus_machines_steps"; `web/test/blocks.machines.test.ts`: "raises through the bounded queue: dropped while draining, one slot while stepping, drained once in machine order", "drops a second raise in one step and a raise chained from the drain, logs each, and stays bounded without a trap".
- [x] U31 The "Button toggles LED mode" example (Off / On / Blink on a
  BUTTON press, TICK every 250 ms toggling the LED in Blink) loads from
  the Examples menu with the replace-confirm, sets its machine and adds
  LED and BUTTON from the board's suggestions (BUTTON: a pulled-up input
  on the board's BOOT button or, on the Picos, GPIO 15), and runs in the
  simulator — `web/test/blocks.machines.test.ts`: "runs the mode example on pico2 (LED GPIO 25, BUTTON GPIO 15): PRESS steps Off -> On -> Blink -> Off and TICK toggles the LED in Blink", "runs the mode example on esp32 (LED GPIO 4, BUTTON GPIO 0): PRESS steps Off -> On -> Blink -> Off and TICK toggles the LED in Blink", "needs LED (output) and BUTTON (input) and raises both of its events"; `web/test/blocks.replace.test.ts`: "loading the mode example sets its machines and adds LED and BUTTON from the board's suggestions", "treats machines as work: a payload with machines but no blocks or pins asks before being replaced", "compares the generated code including the machines"; `web/test/onboarding.test.ts`: "suggests a BUTTON pin per board (input, pull-up) that passes its pin rules with the LED (Rust checkPins), outside the default table"; `web/test/blocks.build.test.ts`: `example "mode" compiles and passes checkAbi (esp-base)`.
- [ ] U32 The States view (a sub-view beside Blocks and Pins) edits
  machines with the Pins view's keyboard grid (shared `ui/grid.ts`): a
  transition list by default (state, event, structured guard of up to
  three "pin op value" terms joined by all / any, next state, up to four
  structured actions) and an optional read-only state × event matrix
  whose cells jump to their row or add one; problems under their row with
  `aria-describedby`, errors and warnings styled apart, fixes as buttons;
  renaming a state, event or machine renames the blocks that name it;
  while simulating, the current state is highlighted in the tables and
  named in a live line in the simulator panel. The view's decisions are
  tested (`web/test/states.view.test.ts`: "renames the state, its rows, the initial state and the blocks when the name is valid and free", "does not merge references when the typed name collides with another state", "lists each cell's rows with next state and guard marker, and labels holes", "counts only errors on the tab, since warnings do not block compiling", "says the state and the transition that led to it"), but the page itself was verified in headless Chrome only (1280×900 and 390×844: page `scrollWidth` equal to the viewport, the mode example loaded after the confirm, a duplicate unguarded row blocked Compile at stage states and switched to the view, and two BUTTON presses in the simulator showed "State: Mode = Blink (from On on PRESS)" with the Blink row highlighted), not by a DOM test, so it stays unchecked.

- [x] U33 Flows are part of the payload model: version 3 makes `logic`
  the Blocks workspace followed by at most 8 flows, each an identifier, a
  free-text name, nodes (id, kind, canvas position 0..4000, properties)
  and wires (output port to input port). Node kinds are a closed set
  reusing the machines' types: entry (on start, every N ms, on a message,
  on a pin edge by label, when `<machine>.<state>` is entered), action
  (exactly an `ActionRef`), branch (an `Expr`), repeat (a count) and
  sequence (2 to 4 steps). Version 3 also lets an `ActionRef` raise name
  its machine and adds a state-test leaf to `Expr`. The shape check is
  strict, and version-1 and version-2 files parse to version 3 with no
  flows and byte-for-byte the same generated code — `web/test/model.test.ts`: "rejects unknown shapes instead of dropping them", "round-trips flows, keeps them across workspace edits and copies them", "migrates a version-2 model to version 3 losslessly (no flows, same code)", "migrates a version-1 model to version 3 losslessly (no machines, same code)"; `web/test/flows.model.test.ts`: "names each kind's ports in run order; a sequence has 2 to 4 steps", "connect keeps one wire per port and per input, and refuses self, entry and loop wires", "removing a node drops its wires; changing its kind drops wires from ports it lost; moves clamp", "renames pins, machines, states and events in every reference".
- [x] U34 Flows are checked in Rust by the no_std `state-table` crate's
  `flow` module (no heap, no recursion, built for `thumbv6m-none-eabi`)
  through protocol-wasm `checkFlows`, with the tables' issue and fix
  shape: at most 8 flows, 64 nodes and 128 wires; flow ids unique
  identifiers and node ids unique identifiers; exactly one entry; every
  period, key, pin, machine and state an entry names valid and of the
  right pin function (an edge needs a GPIO input; fix: add it); actions
  and branch conditions by the tables' own rules, a raise naming an
  existing machine and event (fix: add the event to that machine);
  repeat 1..10000, sequence 2..4; wires naming existing nodes, real
  output ports and a non-entry input, each output port and each input
  wired at most once; no cycles (a repeat's body loops by itself), an
  error on each wire of one; nodes the entry does not reach, empty
  repeats and empty branches are warnings and do not stop Compile; errors
  do (stage "flows") — `cargo test -p state-table flow`: "the_mode_example_as_flows_has_no_issues", "every_node_kind_and_port_wired_into_a_tree_is_clean", "a_flow_has_exactly_one_entry", "flow_and_node_ids_are_identifiers_and_unique", "sizes_are_bounded_and_an_oversized_flow_is_not_checked_further", "wires_need_known_nodes_real_ports_and_no_entry_target", "each_output_port_and_each_input_is_wired_at_most_once", "a_cycle_is_an_error_on_each_of_its_wires_even_through_a_repeat_body", "nodes_the_entry_does_not_lead_to_and_empty_repeats_and_branches_are_warnings", "entries_check_their_period_key_pin_and_state", "actions_and_conditions_follow_the_table_rules_and_raises_name_their_machine", "repeat_counts_and_sequence_steps_are_bounded"; `cargo test -p protocol-wasm flows`: "the_mode_example_flows_are_clean", "graph_messages_name_the_other_wire_and_say_what_to_do", "entry_and_action_messages_use_the_tables_wording_with_fixes", "a_flow_without_an_entry_and_a_loop_are_errors"; `web/test/flows.model.test.ts`: "finds no issue in the mode example's flows", "reports a missing entry, a merge, an unknown event with an add fix and an unreachable node, by index", "checks branch conditions' state tests and pins like table guards"; `web/test/flows.gen.test.ts`: "stops the build at stage flows on a flow error and never on a warning".
- [x] U35 Machine tables accept the version-3 additions: a guard's state
  test ("machine M is in state S") and a raise naming another machine's
  event, through the same bounded queue (one external raise from any
  source still runs at most 1 + machines steps). Overlap stays exact: a
  state test is a 0/1 leaf and assignments with one machine in two states
  are skipped — `cargo test -p state-table`: "state_tests_of_one_machine_exclude_each_other_in_the_overlap_check", "guard_state_tests_must_name_a_machine_and_its_state", "a_raise_naming_another_machine_needs_that_machine_and_event", "state_leaves_read_through_the_reader_and_exclude_each_other"; the U30 bound tests unchanged.
- [x] U36 One statement IR behind every logic source: Blocks, table rows
  and entries, and flows all build `web/src/blocks/stmt.ts` statements
  (lines, if / else if / else on i32 conditions, constant-count for) and
  print them with one iterative printer, sharing the lowering of the
  model's `Expr` and `ActionRef`; the Blocks output is byte-for-byte what
  it was (verified for this change on every workspace the test suite
  generates, and kept by the fixture tests) — `web/test/flows.gen.test.ts`: "prints nested if / else if / else and for loops with two spaces per level, iteratively", "lowers the model's expressions and actions, state tests and raises through the host", "generates byte-identical Blocks code when there are no flows"; `web/test/blocks.generator.test.ts` fixture tests ("blink (esp-base) matches test/fixtures/blocks/blink.as and compiles" and the other fixtures); `web/test/blocks.machines.test.ts`: "generates byte-identical code without machines".
- [x] U37 Flows generate bounded code: the tree under the entry lowers to
  straight-line statements (a branch to `if`, a repeat to a constant
  `for`, a sequence to its steps in order) placed where the matching hat
  block's body goes (init, the shared tick, the message handler, the pin's
  interrupt, the state's enter function); each node outside a repeat body
  logs `flow <id>: <node>`; a bad flow is reported and left out and the
  output still compiles — `web/test/flows.gen.test.ts`: "lowers branch, repeat and sequence onto the shared if / for, logging each node outside repeat bodies", "places each entry's body where its hat block's would go", "reports bad flows, leaves the bad parts out and still emits valid code"; `web/test/blocks.build.test.ts`: `example "mode-flows" compiles and passes checkAbi (esp-base)`; `web/test/blocks.generator.test.ts`: "mode-flows (esp-base) matches test/fixtures/blocks/mode-flows.as and compiles".
- [x] U38 The "Button toggles LED mode" example drawn as flows (a BUTTON
  edge raising Mode.PRESS, every 250 ms raising Mode.TICK, entering
  Mode.Blink logging) produces the same simulator trace as the Blocks
  version: every log line, publish, pin setup, pin write and interrupt,
  and the LED level after each step, apart from the flows' own `flow`
  lines — `web/test/flows.gen.test.ts`: "produces the same simulator trace as the Blocks version on pico2", "produces the same simulator trace as the Blocks version on esp32".
- [ ] U39 The Flows view (a sub-view beside Blocks, Pins and States)
  edits flows on a hand-written SVG canvas (drag nodes, drag a wire from
  an output port onto a node, select and delete nodes and wires, pan by
  dragging the background, zoom buttons, arrow keys move the focused
  node) and in an outline of the same flow in run order (each port a menu
  of nodes it may lead to or a new node, Earlier / Later, Delete), with a
  palette, Undo for the last 50 changes and a properties grid (grid.ts)
  for the selected node; problems mark their node or wire and list with
  fixes; while simulating, each flow's latest run is highlighted and named
  in a line in the simulator panel; on a phone the outline is the default
  and the canvas scrolls inside its box. The view's decisions are tested
  (`web/test/flows.view.test.ts`: "places the input on top and outputs along the bottom in run order", "says what each node does", "makes new entries, actions and conditions from the pins and machines, keeping what applies", "offers as targets only nodes that keep the flow a tree, and reorders a chain", "keeps at most fifty undo steps", "maps issues to nodes, counts errors on the tab, and turns fixes into changes", "names the node each flow last ran in the simulator line"; `web/test/flows.model.test.ts`: "lists the outline in run order with each port's chain under its node, then nodes nothing leads to", "parses flow log lines and keeps each flow's latest run"), but the page itself was verified in headless Chrome only (1280×900 and 390×844: page `scrollWidth` equal to the viewport, the canvas box 356 px wide scrolling 576 px on the phone, a real mouse drag moved a node and rewired a port, a duplicate flow name, a 5 ms period and an unreachable node were reported and blocked Compile at stage flows, two Undos restored them, and two BUTTON presses highlighted the Press flow's nodes), not by a DOM test, so it stays unchecked.

### Boolean wiring, board readiness, mwctl in the browser (WR…, RD…, WB…)

A board is customised without writing a payload: a **wiring** connects
digital inputs to named boolean channels, channels through boolean
functions to channels, and channels to digital outputs. Those are the only
three connections. The wiring is described on mwctl's command line or
drawn on the web page's canvas, compiled to an ordinary payload, and
written to the board by mwctl, which also runs inside the page. Nothing
needs a server beyond static files.

Parts: `tools/wire-core` (`no_std` + alloc, no I/O: model, check,
reference evaluation, compiler), `mwctl wire` and `mwctl probe`
(`tools/mwctl/src/wire.rs`, `ready.rs`), mwctl built for `wasm32-wasip1`
(`src/webport.rs`), and the web page's host for it and its Wire tab
(`web/src/mwctl/`, `web/src/ui/wirePage.ts`).

Boards with a USB serial port, by how the base firmware gets on
(`ready::family`, the USB ids of `tests/hil/boards.py`):

| family | flash | then |
|---|---|---|
| Espressif USB-Serial-JTAG; UART bridges (CP210x, CH340, CH9102, FT232R) | directly over the serial port: the ROM bootloader, entered by the client through DTR/RTS (the Flash tab's esptool-js, espflash) | payloads over the same port |
| rp-base (Pico, Pico 2) | a UF2 in BOOTSEL mode (no serial port there); afterwards the firmware's own A/B updater | payloads over USB CDC |
| RT1050-EVKB | the firmware's A/B updater (`mwctl fw update`) | payloads |
| micro:bit v2 (DAPLink VCOM) | the repository's nRF52 bootloader, entered by hand (`mwctl reflash`) | protocol only |
| Arduino / Adafruit native USB | a bootloader the client starts by opening the port at 1200 baud | no base firmware yet: recognised and said so |

- [x] WR1 Statements, one per argument, build the wiring:
  `CHANNEL=gpioN[,pullup|pulldown][,invert]` (input),
  `CHANNEL=FUNCTION(CHANNEL,...)` (`and`, `or`, `xor`, `nand`, `nor`,
  `xnor` of 2 to 8 channels, `not` of one) and `gpioN=CHANNEL[,invert]`
  (output), in any order. A malformed statement, a nested function, a
  second source for a channel, a second channel for an output and a pin
  used twice with other options are refused with the statement quoted; one
  pin may drive several channels. `text::format` writes a graph back as
  statements that parse to the same graph, and `text::command_line` as the
  whole `mwctl wire` line —
  `wire-core` `tests/wire.rs`: `wr1_statements_build_the_graph_and_format_back`, `wr1_statements_say_what_is_wrong_with_them`.
- [x] WR2 The graph is JSON in graph-core's shape (`name`, `nodes` of
  `id` / `kind` / `config`, `edges` of `[from, to]`) plus `period_ms`
  (default 10) and a canvas position per node; unknown fields and kinds
  are errors. `Graph::layout` places nodes without a position in a column
  per stage and keeps the positions that are set —
  `wr2_the_json_form_round_trips_and_is_strict`, `wr2_layout_puts_stages_in_columns_and_keeps_set_positions`.
- [x] WR3 `check` reports every problem at once, each naming its node or
  edge: only input → channel, function → channel, channel → function and
  channel → output connect (with what to do instead); a channel and an
  output have exactly one source; a function reads 1 (`not`) or 2 to 8
  channels; no loops; unique ids, channel names of `a-z0-9_` (at most 24,
  not a pin word or a function name), one node per pin, a period of 10 to
  60000 ms, at most 128 nodes and 256 edges. An unused input, channel or
  function and a wiring without an output are warnings and do not stop a
  build — `wr3_connections_follow_the_three_rules`, `wr3_sources_pins_loops_and_names_are_checked`.
- [x] WR4 Pins follow the chip when it is known: `board-pins`' map says a
  pin does not exist, is the board's (with the reason) or is input-only;
  without a chip only the wiring's own rules apply —
  `wr4_pins_are_checked_against_the_chip`; mwctl `wire::tests::wr7_the_chip_decides_the_pin_rules`.
- [x] WR5 The payload is written out byte by byte, with no compiler: ABI
  1 imports only and only the ones it calls, `memory` (one page), `init`
  and `tick`. `init` configures inputs with their pull and outputs, logs a
  line per refused pin and `wire <name>: N in, M ch, K out`, sets the tick
  to the period and runs the first scan; a scan reads every input (a read
  error is false), evaluates the channels in dependency order and writes
  an output only when its level changed. No loops, no allocation —
  `wr5_the_payload_sets_up_the_pins_and_follows_the_inputs`, `wr5_a_refused_pin_is_logged_and_reads_false` (in `wasm-host` against a fake board).
- [x] WR6 The payload computes what `Plan::eval` computes: every function
  on every input combination, inverted outputs, chains through channels
  stated in any order, the widest function —
  `wr6_every_function_matches_the_reference_on_every_input`, `wr6_functions_chain_through_channels_in_any_statement_order`, `wr6_the_largest_function_and_a_wiring_without_outputs_load`.
- [x] WR7 `mwctl wire <STATEMENT>... | --json <FILE>` (`-` is stdin) with
  `--name`, `--period`, `--chip`: errors and warnings on stderr, status 1
  and nothing written when an error stops the build —
  mwctl `wire::tests::wr7_statements_build_a_payload_with_name_and_period`, `wr7_the_json_file_is_the_same_wiring_and_excludes_statements`.
- [x] WR8 `--emit report` prints one JSON object for a page: `ok`, the
  issues with their node or edge, the statements, the command line, the
  wiring with every node placed, and the payload's size; `--emit
  statements` and `--emit json` convert between the spellings —
  `wire::tests::wr8_the_report_is_json_a_page_can_read`.
- [x] WR9 `wire` needs somewhere to put the payload: `-o`, `--emit`, or
  `--port`, where it reads `sys/info`, checks the wiring against that
  chip, refuses to start on firmware without the runtime, uploads (signed
  with `--key` / `--pkcs11` / `--version` as `upload` does) and starts
  (`--no-start`) — `cli::tests::wr9_wire_takes_statements_or_json_and_somewhere_to_put_the_payload`; the upload itself in `web/test/mwctl.test.ts` (WB4).
- [x] RD1 A port's USB id names its family (`ready::family`), the table
  above; the FT4232H shared by JTAG adapters is not in it —
  `ready::tests::rd1_usb_ids_parse_and_name_their_family`.
- [x] RD2 A base firmware that answers `sys/info` is `ready: update`,
  with its chip, firmware, ABI, capacity and whether it runs payloads —
  `rd2_a_base_firmware_that_answers_is_ready_to_update`. Run 2026-11-25
  on the MIMXRT1050-EVKB over both its ports (`1fc9:0094`, `1366:0105`):
  `ready: update`, `chip: rt1050`, `payloads: run`.
- [x] RD3 Otherwise, where an Espressif chip may be (its families and an
  unknown id), one ROM `SYNC` is sent; a reply is `ready: flash`, method
  `esp-rom`, listening now —
  `rd3_a_rom_that_answers_sync_is_ready_to_flash_now`, `rd3_the_sync_frame_and_its_reply_are_the_rom_protocol`.
- [x] RD4 A silent port is judged by its family (`esp-rom` through
  DTR/RTS, `rp-bootsel`, `ab-update`, `nrf52-reflash`, `touch-1200`), an
  unknown one is `ready: unknown`; `SYNC` is never sent to a family that
  cannot hold an Espressif chip; the board is never reset —
  `rd4_a_silent_port_is_judged_by_its_family`, `rd4_sync_is_sent_only_where_an_espressif_rom_may_listen`.
- [x] RD5 `mwctl --port <PATH> probe [--usb VID:PID]` prints `name:
  value` lines, the first `ready: update|flash|unknown`; `--timeout`
  defaults to 500 ms — `cli::tests::rd5_probe_needs_a_port_and_takes_the_ports_usb_id`.
- [ ] RD6 On hardware: an ESP32 held in download mode answers `SYNC` and
  is reported `esp-rom`, listening; a Pico in BOOTSEL has no serial port
  and so is not seen at all (a page would need WebUSB). Not run.
- [x] WB1 mwctl builds for `wasm32-wasip1` unchanged but for its port:
  `serialport` and `cryptoki` are native-only dependencies, `webport.rs`
  is the port behind five `mw_port` imports (`open`, `write`, `read` with
  a timeout, `signals`, `close`; the only `unsafe` in mwctl), token
  commands say a browser has none. The page's host (`mwctl/host.ts`)
  gives it arguments, stdin, an in-memory file tree, stdout and stderr
  through the WASI calls it imports, and exit statuses 0, 1 and 2 arrive
  as they do in a terminal —
  `web/test/mwctl.test.ts`: "is the command-line tool: help, usage errors and exit statuses", "reads and writes the page's files and stdin", "has no port unless the page gives it one, and no tokens", "splits a typed command line like a shell".
- [x] WB2 mwctl stays synchronous: the imports that wait (the port, the
  sleep) are `WebAssembly.Suspending` and `_start` is
  `WebAssembly.promising` (JavaScript Promise Integration; Node 24 behind
  `--experimental-wasm-jspi`, set for vitest). Without it, commands that
  never wait still run, so the wiring is checked and built in any browser
  and written only where the port can be awaited. `mwctl/port.ts` is
  `--port web` over a Web Serial port: a pump reads it continuously (a
  port nobody reads overruns, and a write must not wait for a read), both
  control lines are released on open, and the port is closed after every
  command — "has Promise Integration here, as Chrome does", and every
  test below that talks to the fake board.
- [x] WB3 The page reacts to a board: for each granted port, already
  there or plugged in later (`navigator.serial`'s `connect`), it runs
  `mwctl --port web probe --usb <id>` and shows the verdict; a port that
  is unplugged is forgotten (`PortManager.adopt` / `forget`); `esp-rom`
  offers the Flash tab —
  "is ready to update when a base firmware answers", "is ready to flash when only a ROM bootloader answers, or by its USB id", "reports a port that cannot be opened", "reads probe's lines and a port's USB id", "watches granted ports: those already there, plugged in and unplugged".
- [x] WB4 The page holds no wiring rule: every edit is sent to `mwctl
  wire --json ... --emit report`, a connection is added only if mwctl
  does not report that edge as an error (its message is shown), and the
  command line it prints is editable and replaces the graph. "Write to
  board" is `mwctl --port web wire --json ...`: the fake board (the Rust
  loader) receives exactly the bytes `-o` writes, starts them, and its
  output follows its inputs; a pin the board's chip lacks stops it after
  `sys/info` —
  "the command line and the graph are the same wiring", "builds a wiring by editing: add, name, set pins, connect", "keeps fifty undo steps and survives storage", "the built payload follows its inputs in the simulator", "writes the wiring to the board: checked for its chip, uploaded, started, running", "refuses before sending anything when the board's chip lacks a pin", "does not start a wiring on firmware without the runtime".
- [ ] WB5 The Wire tab: an SVG canvas where nodes are dragged, a
  connection is dragged from a node's output port onto a node (or picked
  from a menu, for keyboards and phones), arrow keys move the focused
  node, Delete removes the selection; problems mark their node or edge
  and list with "show"; Undo, an example, the pin rules of the connected
  board or a chosen chip, Simulate (Space or a double-click flips an
  input's pin, high pins light), Download .wasm, hand-off to the Device
  tab, and a console that runs any mwctl command. Verified in headless
  Chromium 158 only (real mouse and key events at 1280×900: a node moved
  by its drag, two connections drawn, input → output refused with mwctl's
  sentence, a channel renamed, the command line applied and undone, the
  ESP32 input-only pin reported, the simulated output lit, the wiring
  kept across a reload; page `scrollWidth` within the viewport at 390
  px), not by a DOM test, so it stays unchecked.
- [ ] WB6 On hardware from Chrome over Web Serial: a plugged-in board
  probed without a click, and a wiring written and running on a Pico 2
  and an ESP32-S3. Not run (headless Chromium cannot be granted a port).
  A claimed board refuses the page's unsigned upload: sign with `mwctl
  wire --port ... --key`, or send the payload to the Device tab.

#### Multi-rate signals, topological updating and accelerated SIL (SP…, MS…, TU…, TR…, SIL…)

The wiring grew from booleans to a multi-rate signal graph. A channel
carries an `i32` (a boolean is 0 or 1; boolean functions read nonzero as
true). One table (`wire-core` `spec.rs`) lists every kind with its class,
how many channels it reads, whether it keeps state, and its settings with
ranges; the check, the statement grammar, the plan, the compiler and the
page's palette (`--emit report`'s `kinds`) all read it.

| class | kinds |
|---|---|
| source | `input`, `analog` (`adc_read`, 0..4095), `const` |
| function, stateless | `and or xor not nand nor xnor`, `add sub mul min max abs`, `gt lt ge le eq ne`, `select`, `scale` (mul, div), `clamp` (lo, hi) |
| function, stateful | `delay` (z⁻¹), `lowpass` (shift), `mean` (n: integrate and dump), `diff`, `hyst` (lo, hi), `debounce` (n), `rising`, `falling`, `count`, `latch`, `ton` (ms) |
| sink | `output`, `pwm` (timer, channel, freq_hz) |

Rates: the wiring's `period_ms` is the base tick (at least 10 ms, the
ABI's shortest `set_tick`). A source, function or sink may set its own
`period_ms`, a multiple of the base (statement suffix `@100ms`), and
updates on the ticks its divisor divides. A channel has no rate: it holds
the last value written, so a slower reader samples and a faster one sees
a held value.

Updating: one dependency order over the whole graph, with the edges into
`delay` nodes left out. On each tick the due nodes update in that order;
a due delay emits its state at its place and captures its input at the
end of the tick. So every node sees this tick's values of what it depends
on, and a loop is legal exactly when a delay is in it.

- [x] SP1–SP9 Every kind computes in the payload what the reference
  (`plan::Sim`) computes, tick by tick over long pseudo-random inputs with
  negative and extreme values; settings are checked against their ranges
  and allowed only on their kinds; `pwm` opens each timer once and sets a
  duty only when it changed; analog and PWM pins follow the chip's ADC and
  PWM tables — `wire-core` `tests/signal.rs` `sp1_*` … `sp9_*`.
- [x] MS1–MS5 A node's period must be a multiple of the base; nodes at
  10, 100 and 1000 ms in one wiring update on their own ticks and read
  held values across rates; `mean` decimates; statements carry `@Nms` and
  format back — `tests/signal.rs` `ms1_*` … `ms5_*`; mwctl `ms1_*`.
- [x] TU1–TU5 One global order with delay inputs cut; a divider and an
  accumulator through `delay` match the reference; a loop without a delay
  is an error on its nodes — `tests/signal.rs` `tu1_*` … `tu5_*`.
- [x] TR1–TR3 A traced channel is published on `wire/<name>` as 4 bytes
  LE when its driver updated and the value changed (and on the first
  scan); `publish` is imported only then; `--trace [a,b]` —
  `tests/signal.rs` `tr1_*` … `tr3_*`.
- [x] MS6–MS9 From the page through the real mwctl: the kinds list; a
  divider through a delay at 100 ms toggles every 100 ms of virtual time;
  an ADC step through `mean`, `lowpass` and `hyst` at slower rates turns
  its output on after the step; a loop without a delay and a period that
  is not a multiple are mwctl's errors —
  `web/test/mwctl.test.ts` "MS6: …" … "MS9: …".
- [x] SIL1–SIL17 Software in the loop in the browser: the payload that
  would be written runs in `wasm-host` compiled to WASM on a virtual
  clock that only the engine advances (`web/src/mwctl/sil.ts`). Stimulus
  waveforms (const, step, square, sine, ramp, pulse, seeded noise) drive
  digital and analog inputs; loopbacks feed an output or a PWM duty back
  to an input through a first-order lag and gain (a plant); pin writes,
  PWM duties and `wire/*` publications are recorded on change with their
  virtual time, decimated past a cap keeping spikes. Speed is `max` or N×
  real time (virtual time never ahead of wall time × N); the run yields
  between slices, can be aborted, and a trap ends it with the traces so
  far — `web/test/sil.test.ts` "SIL1: …" … "SIL17: …". Measured in Node 24
  on the lamp wiring: 60 s at a 10 ms step in 23 ms warm (95 ms cold), 600
  s in 93 ms.
- [x] SIL18–SIL22 The panel (`ui/silPanel.ts`, plots in `ui/silPlot.ts`):
  labelled controls, a waveform's own parameters, loopbacks added and
  removed, a run plotted on one time axis with its speed-up, and build
  failures, traps and Stop in the status line —
  `web/test/silPanel.test.ts` (jsdom).
- [ ] SIL23 In the Wire tab the panel builds the current wiring with every
  channel traced and plots it; the palette and the property editor come
  from mwctl's `kinds`. Verified in headless Chromium 158 only (the
  thermostat-and-divider wiring of MS7/MS8 applied from the command line:
  60 s simulated in 0.15 s, 407× real time, nine traces; page
  `scrollWidth` within 390 px), so it stays unchecked.
- [ ] MS10 On hardware: a multi-rate wiring with an ADC and a PWM output
  on a Pico 2 behaves as its simulation. Not run.

Limits to know: values are integers (no fixed-point helpers beyond
`scale`); the base tick cannot go below 10 ms; a traced channel costs one
publication per change; the simulation's plant is a lag and a gain, not a
model you write; function names and `adcN` cannot name a channel. Base
firmware flashing is still the Flash tab's and the UF2 download's, not
mwctl's.

#### Model-based blocks (EX…, KF…, CB…)

Two kinds compute in `f64` from expressions: `ukf` (an unscented Kalman
filter) and `cbf` (a control barrier function safety filter). Their
settings are expressions over `x0…`, `u0…`, `dt` and `pi` (`wire-core`
`expr.rs`): `sqrt`, `abs`, `sin`, `cos`, `tanh`, `sq`, `min`, `max`,
`atan2` — a function is offered only when the payload and the reference
compute it with the very same IEEE operations (`real.rs`). `sin`/`cos`,
`atan2` and `tanh` are fixed straight-line kernel programs (fdlibm's
sine and arctangent, Cephes' tanh; no `exp` anywhere), interpreted by
the reference and emitted as helper functions in the payload, so both
sides agree bit for bit.

- [x] EX1–EX6 Expressions parse with the usual precedence and print
  back; a mistake names its expression and column; hand values;
  symbolic derivatives match central differences; `sin` and `cos` are
  within their documented bound of `libm`; a compiled expression equals
  the reference to the last bit (a sine amplifies the last bit into the
  output) — `wire-core` `tests/model.rs` `ex1_*` … `ex6_*`.
- [x] EX7 `atan2(y,x)` is one fixed kernel program: within 5e-16
  relative of `libm::atan2` over the four quadrants (measured 2.9e-16),
  and bit for bit on the axes, at `(0, 0)` with signed zeros
  (`atan2(±0, -0) = ±pi`) and at infinities; it differentiates as
  `(x y' - y x')/(x² + y²)`, checked against central differences in the
  negative-x quadrants too; compiled, it equals the reference to the
  last bit — `tests/model.rs` `ex7_*`.
- [x] EX8 `tanh(x)` is one fixed kernel program without `exp` (Cephes'
  rational on `|x| ≤ 0.625`, exact power-of-two halvings undone by the
  doubling identity, exactly ±1 from `|x| ≥ 20`): within 5e-16 relative
  of `libm::tanh` (measured 4.1e-16), the sign of zero kept; it
  differentiates as `(1 - tanh²) x'`, checked against central
  differences into the saturation region; compiled, it equals the
  reference to the last bit — `tests/model.rs` `ex8_*`.
- [x] EX9 Compiled without any sine the helper function indices shift
  (`atan2` takes `sin`'s slot) and the payload still equals the
  reference on every tick — `tests/model.rs` `ex9_*`.
- [x] KF1–KF9, CB1–CB6 The filter and the safety filter against plain
  `f64` references, tick by tick through the payload —
  `tests/model.rs` `kf1_*` … `kf9_*`, `cb1_*` … `cb6_*`.

### Interrupts and DMA (ABI 2)

Payloads handle GPIO edges, hardware timer alarms, DMA completion and
secondary-UART receive, and start SPI-master and UART DMA transfers.
Payload code never runs in interrupt context: ISRs timestamp events into a
bounded queue and the main loop dispatches them to the `on_irq` export. DMA
uses firmware-owned buffers copied to and from guest memory.

- [x] D1 ABI 2 is a superset of ABI 1 (new imports, optional `on_irq`
  export, `Busy` error) defined once in `wasm_abi` —
  `wasm_abi::tests::import_table_is_unique_and_searchable`,
  `error_codes_round_trip`.
- [x] D2 The event queue is bounded and never blocks: FIFO order, timer and
  UART RX coalescing, drop-and-count on overflow, per-source purge —
  `wasm_abi::events::tests::*`.
- [x] D3 Peripheral arguments (edges, timers, SPI config and lengths, UART
  config and lengths) are validated in one place —
  `wasm_abi::periph::tests::*`.
- [x] D4 `wasm-host` implements every ABI 2 import through `Device`, dispatches
  queued events to `on_irq` with fuel metering, and still loads ABI 1
  payloads — `wasm-host/tests/irq.rs` (`d4_*`, 16 tests, including
  `d4_abi1_module_still_loads_and_runs`,
  `d4_infinite_loop_in_on_irq_runs_out_of_fuel_and_poisons`); `abi::tests::
  spi_transfer_checks_arguments_before_pointer`, `uart_write_and_read_targets`.
- [x] D5 The firmware's GPIO, timer, DMA and UART ISRs only enqueue (bounded
  work, no allocation, no payload calls); overflow is reported via
  `irq_overflow` and `sys/log` —
  `firmware` `periph::tests::d5_gpio_event_respects_edge`, `d5_overflow_is_reported_once_per_rise`, `d5_isr_pushes_are_bounded_and_counted`, `claims::tests::d5_irq_pins_do_not_collide`; ISRs bound at compile time with `#[handler]` (`shell/gpio.rs`, `shell/timer.rs`); esp32/esp32s3 builds. Hardware delivery untested.
- [x] D6 SPI master transfers (bus 0) run on DMA with firmware-owned buffers;
  completion raises `DmaDone`; `dma_read` returns the received bytes —
  `claims::tests::d6_spi_pins_are_checked_against_the_chip`, `d6_reopening_spi_replaces_its_pins`, `dma::tests::d6_transfer_lifecycle_and_consuming_read`, `d6_errors_and_aborts_return_to_idle`, `periph::tests::d6_d7_completion_events`; SPI2 with DMA (`DMA_SPI2` on ESP32, GDMA on S3) in `shell/spi.rs`. Hardware untested.
- [x] D7 Secondary UART 1 transmits with DMA (or the chip's closest
  equivalent, documented per chip) and buffers received bytes, raising
  coalesced `UartRx` events —
  `claims::tests::d7_uart_pins_avoid_console_flash_usb_and_other_owners`, `dma::tests::d7_uart_tx_uses_the_same_machine`, `ring::tests::d7_ring_keeps_order_across_wrap`, `d7_ring_drops_and_counts_overflow`. Per chip: esp-hal 1.2 has no usable UART DMA (no UHCI on ESP32; S3 UHCI cannot share a gapless RX ring), so both use the interrupt-driven async FIFO driver, documented in `firmware/src/shell/uart1.rs`.
- [x] D8 Hardware timers 0–3 deliver one-shot and periodic alarms with
  microsecond timestamps; stopping a timer purges its pending events —
  `timers::tests::d8_one_shot_fires_once`, `d8_periodic_rearms_on_its_grid_and_counts_missed_periods`, `d8_four_timers_fire_in_deadline_order`, `d8_stop_and_restart`; four timers multiplexed on TIMG1 alarm (`shell/timer.rs`). Accuracy untested on hardware.
- [x] D9 Payload SDK exposes interrupts, timers, SPI and UART safely, with
  examples (button IRQ, SPI loopback, UART echo) and WAT/AssemblyScript
  templates — `mw-payload` `irq::tests::*`, `rt::tests::on_irq_*`,
  `rt::tests::reentrant_on_irq_is_dropped`, `dma::tests::*`,
  `spi::tests::*`, `uart::tests::*`, `timer::tests::*`,
  `gpio::tests::irq_helpers`; `abi-check` `tests::rejects_bad_on_irq_signature`,
  `tests::event_sources_require_on_irq` and `tests/payloads.rs`
  (`rust_button_example`, `rust_spi_loopback_example`,
  `rust_uart_echo_example`, `wat_button_template`, `wat_timer_template`,
  `as_button_template`, `as_spi_template`); run end to end in `payload-sim`.
- [x] D10 The desktop and browser simulators provide virtual GPIO edges,
  timers, an SPI loopback device and a UART terminal, so ABI 2 payloads run
  without hardware — desktop: `tools/payload-sim/tests/d10.rs` (`d10_*`);
  browser: `protocol-wasm` `d10_*` (timers, edges, SPI loopback/pattern, UART,
  overflow, bounded dispatch, trap in `on_irq`) and `web/test/abi2.test.ts`
  (including the real `payloads/templates` ABI 2 templates).

### PWM, ADC and I2C (ABI 3)

Payloads drive PWM outputs, sample analog inputs and talk to I2C targets.
The board owns the pin mapping: a PWM `(timer, channel)` and an I2C bus
name fixed pins, and an ADC read names a board pin. I2C transfers are
synchronous and bounded (`periph::MAX_I2C` = 64 bytes each way), so the
payload SDK can offer the blocking `embedded-hal` traits; PWM and ADC calls
complete immediately. None of these raise events.

SPI (ABI 2) and I2C (ABI 3) per base firmware:

| board | SPI | I2C |
|---|---|---|
| ESP32 (ESP32-CAM, `firmware/`) | bus 0: SPI2 with DMA, payload-chosen pins | bus 0: SDA 26 / SCL 27 (the camera's SCCB), up to 400 kHz |
| ESP32-S3 (`firmware/`) | bus 0: SPI2 with GDMA, payload-chosen pins | bus 0: SDA 5 / SCL 6 (a `Profile` constant), up to 400 kHz (E24) |
| ESP32-C3 (`firmware/`) | no payloads run (no `wasm` runtime: wasmi needs CAS atomics) | same |
| ESP8266 (`firmware-esp8266/`) | no payloads run (too little DRAM for wasmi) | same |
| Pico 2, RP2350 (`firmware-rp/`) | bus 0 on SPI0 or SPI1, pins checked against the function table, FIFO pumped (V15, V17) | buses 0 (GP4/GP5) and 1 (GP6/GP7), up to 1 MHz (V16) |
| Pico, RP2040 (`firmware-rp/`) | no payloads run (no CAS atomics); the bus drivers are built and the pure core host tested | same |
| RT1050-EVKB (`firmware-imxrt/`) | not offered (`Unsupported`; LPSPI1 is on the board map only) | bus 0: LPI2C1 on A4/A5 (GPIO_AD_B1_01/00), 10 kHz–1 MHz; the FXOS8700CQ (0x1F) and WM8960 (0x1A) are `Busy` while their source route runs |

- [x] X1 ABI 3 is a superset of ABI 2 (six imports appended to
  `wasm_abi::IMPORTS`, `ABI_VERSION` 3), and ABI 1 and ABI 2 payloads still
  load because imports are checked by name and signature only —
  `wasm_abi::tests::revisions_are_prefixes_of_the_import_table`,
  `import_table_is_unique_and_searchable`; `wasm-host/tests/abi3.rs`
  `x1_every_import_links_and_older_revisions_still_load`; `abi-check`
  `tests/payloads.rs` `abi2_examples_import_no_abi3_functions`,
  `abi1_examples_import_no_abi2_functions`.
- [x] X2 The new `Device` methods default to `Unsupported`, so existing
  boards compile unchanged, and device errors reach the payload as codes —
  `x2_device_errors_pass_through_and_defaults_are_unsupported`; the ESP
  firmware builds and passes `cargo test --lib` in `firmware/` without
  changes.
- [x] X3 PWM arguments are validated in one place (timer `< 6`, channel
  `< 4`, frequency 1 Hz to 40 MHz (1 MHz until R15 raised it for camera
  clocks), duty a `u16` where 65535 is always on) —
  `wasm_abi::periph::tests::pwm_rules`;
  `x3_pwm_open_set_stop_and_bad_args`.
- [x] X4 `adc_read` returns a raw 12-bit value (device readings above 4095
  are clamped), rejects pins outside `u8`, and passes `Unsupported` through
  for pins without an analog input — `wasm_abi::periph::tests::adc_rules`;
  `x4_adc_read_returns_raw_values_clamped_and_errors`.
- [x] X5 `i2c_open` and `i2c_transfer` validate bus (`< 2`), clock
  (10 kHz to 1 MHz), 7-bit address and lengths (`<= MAX_I2C`, either may be
  0) before the guest pointers, bound both buffers, copy through host
  buffers, write guest memory only after the device succeeds, and report a
  missing acknowledge as `Transport` —
  `wasm_abi::periph::tests::i2c_rules`;
  `abi::tests::i2c_transfer_checks_arguments_before_pointers`;
  `link::tests::i2c_transfer_leaves_memory_alone_on_error`;
  `x5_i2c_open_and_bad_config`,
  `x5_i2c_write_then_write_read_round_trips_data`,
  `x5_i2c_errors_bounds_and_untouched_memory`.
- [x] X6 The payload SDK exposes PWM channels as `embedded-hal`
  `SetDutyCycle`, analog pins with integer millivolt conversion, and I2C as
  `embedded-hal` `I2c` (write, read, write-read, and transactions of the
  shape "writes, then reads"; other shapes are `Unsupported`), validating
  with the ABI parsers before calling the host, with `unsafe` still confined
  to `sys.rs`; the `dimmer` example builds for `wasm32` and validates —
  `mw-payload` `pwm::tests::*`, `adc::tests::*`, `i2c::tests::*`; `dimmer`
  `tests::*`; `abi-check` `tests::follows_the_import_table_including_abi3`,
  `tests/payloads.rs` `rust_dimmer_example`.
- [x] X7 The desktop simulator provides PWM (records duty), ADC (values
  set with `!adc <pin> <value>`) and an I2C register device at 0x50 on each
  bus — `payload-sim` `sim::periph::tests::pwm_records_duty_per_channel`,
  `adc_values_are_settable`, `i2c_register_device`;
  `sim::tests::abi3_peripherals`, `parses_commands`; `tests/x7.rs`
  `x7_adc_pwm_and_i2c_in_the_simulator`.
- [x] X8 `wasm-host` still builds for `thumbv7em-none-eabihf` (the STM32F407
  target that implements ABI 3 on hardware) —
  `cargo build -p wasm-host --target thumbv7em-none-eabihf`.

#### PWM and ADC on the ESP base firmware (0.5)

The ESP32 and ESP32-S3 base firmware implement `pwm_open`, `pwm_set`,
`pwm_stop` and `adc_read` with esp-hal 1.2's `ledc` and `analog::adc`
drivers (both behind esp-hal's `unstable` feature). The ESP32-C3 (no
runtime) and the ESP8266 are unchanged. The decisions are pure and host
tested in `esp_base` (`chip`, `periph::pwm`, `periph::claims`); the
hardware code is `firmware/src/shell/pwm.rs` and `adc.rs`. The pin tables
below are a contract with payload generators (Skygraph), served by
`sys/board`. The ESP32 row changed once, when the ESP32 build became the
AI-Thinker ESP32-CAM's (R15): 0.5 had GPIO 4, 13, 18, 19, 23, 25, 26, 27,
which on that board are camera data, sync and SCCB lines; (0,0) is now the
camera's XCLK (GPIO 0, a strapping pin) and timers 2–3 are `Unsupported`.

| ABI (t,c) | (0,0) | (0,1) | (1,0) | (1,1) | (2,0) | (2,1) | (3,0) | (3,1) |
|---|---|---|---|---|---|---|---|---|
| ESP32 (ESP32-CAM) GPIO | 0 | 4 | 13 | 14 | — | — | — | — |
| ESP32-S3 GPIO | 11 | 12 | 13 | 14 | 15 | 16 | 17 | 18 |

| chip | `adc_read` pins (ADC1, 11 dB, raw 12-bit) |
|---|---|
| ESP32 | GPIO32–39 |
| ESP32-S3 | GPIO1–10 |

- [x] X9 ABI PWM timers 0–3 are LEDC low-speed timers 0–3 and channel `c`
  of timer `t` is LEDC low-speed channel `2·t + c`, on the fixed pin in the
  table above; timers 4–5, channels 2–3 and a timer the board maps no pin
  to (ESP32 timers 2–3) are `Unsupported`. The pins avoid strapping (except
  the ESP32-CAM's XCLK, GPIO 0), flash/PSRAM, USB, UART0, ADC1 and the
  default I2C pins —
  `firmware` `periph::pwm::tests::x9_abi_timers_and_channels_map_to_ledc_low_speed_channels`,
  `x9_pwm_pins_avoid_strapping_flash_usb_console_adc1_and_i2c`;
  `chip::tests::profiles_match_chips` (`Profile::pwm_pins`, `pwm_pin`).
- [x] X10 A timer gets the widest duty resolution its 80 MHz APB divider
  allows (`div = (clk << 8) / f / 2^bits ∈ 256..=0x3FFFF`, 8.8 fixed point),
  capped at 16 bits on ESP32 and 14 on ESP32-S3; ESP32 falls back to the
  1 MHz REF_TICK when the APB divider overflows (as esp-hal does), and
  ESP32-S3 refuses 1–4 Hz with `Unsupported`. Duty is scaled as
  `raw = (d·2^bits + 32767) / 65535`, so 0 is always low and 65535 always
  high — `periph::pwm::tests::x10_resolution_is_the_widest_the_apb_divider_allows`,
  `x10_low_frequencies_use_ref_tick_on_esp32_and_are_refused_on_esp32s3`,
  `x10_duty_scales_with_rounding_to_the_full_range`.
- [x] X11 `pwm_open` configures the timer and binds both its channels at
  duty 0; reopening retunes the timer and rescales the duties it keeps.
  `pwm_set` on a closed timer is `Busy`; a channel's first `pwm_set` claims
  and routes its pin (`PinBank::route_out(pin, LEDC_LS_SIGn)`, the esp-hal
  channel built with `NoPin` from short-lived handles over the stored
  `LEDC`). `pwm_stop` zeroes both channels, drives their routed pins low as
  GPIO outputs and frees them; stopping a closed timer is a no-op. Payload
  stop (`EspDevice` drop) zeroes all eight channels before the pins are
  released — `periph::pwm::tests::x11_open_binds_both_channels_at_zero_and_reopen_rescales_kept_duties`,
  `x11_set_needs_an_open_timer_and_unmapped_ids_are_unsupported`,
  `x11_stop_returns_routed_pins_and_closes_the_timer`; `shell/device.rs`
  (esp32/esp32s3 builds).
- [x] X12 `adc_read` is an ADC1 one-shot conversion at 11 dB attenuation
  returning the raw, uncalibrated 12-bit value, on ESP32 GPIO32–39 and
  ESP32-S3 GPIO1–10; ADC2 is never used (it conflicts with Wi-Fi). A pin that
  does not exist is `InvalidArgument`, a pin without an ADC1 channel
  `Unsupported`, and a conversion that does not finish within 1 ms
  `Transport`. ADC1 is built at boot with every channel enabled, before the
  pin bank; a read steals the pin's `GPIOn` only inside `adc_read`, with the
  bank slot in `Mode::Analog`, and payload stop rebuilds the slot's `Flex`,
  which takes the pad back from the analog (RTC) mux —
  `chip::tests::x12_adc1_pins_per_chip`;
  `claims::tests::x12_adc_claims_only_adc1_pins`; `shell/adc.rs`,
  `shell/gpio.rs` (esp32/esp32s3 builds).
- [x] X13 PWM and ADC pins are exclusive claims (`Owner::Pwm`,
  `Owner::Adc`): neither can be taken by SPI, UART, a GPIO interrupt or the
  other, a pin held elsewhere is `InvalidArgument`, and plain `gpio_*` calls
  on them are refused until `pwm_stop` (PWM) or payload stop (ADC) —
  `claims::tests::x13_pwm_and_adc_claims_are_exclusive`.
- [ ] X14 On hardware (ESP32 and ESP32-S3): each of the eight PWM pins
  shows the requested frequency and duty on a scope (including 1 Hz on
  ESP32 via REF_TICK, 1 MHz at 6 bits, duty 0 and 65535), reopening retunes
  without a stuck output, `pwm_stop` and payload stop leave the pins low;
  `adc_read` reads about 0 at GND and 4095 near 3.3 V on every ADC1 pin, and
  an ADC pin works as plain GPIO again after the payload stops. Builds
  (`firmware/build.sh esp32`, `esp32s3`; `esp32c3` unchanged); not yet run
  on a board.
- [x] X15 The browser simulator implements the ABI 3 PWM and ADC imports
  like the desktop simulator (X7): PWM records each open timer's frequency
  and channel duties (reopen keeps them, set on a closed timer is `Busy`)
  and reports `pwmOpen`/`pwmSet`/`pwmStop` events; `adc_read` returns the
  value set with `setAdc(pin, value)` (0–4095, 0 until set); `pwm()` lists
  the open timers. It accepts every ABI timer, channel and pin, not just the
  ESP32 tables — protocol-wasm `simulator::periph::tests::x15_pwm_records_duty_per_channel_and_reopen_keeps_it`,
  `x15_adc_values_are_settable_and_bounded`,
  `simulator::tests::x15_device_records_pwm_events_and_reads_set_adc_values`,
  `x15_payload_reads_adc_drives_pwm_and_stop_makes_set_busy` (fixture
  `web/test/fixtures/pwm_adc.wat`); `web/test/abi3.test.ts`.

### Signed payloads (trust)

From 0.4 a device can pin a public key (the root of trust, held by the
browser, by `mwctl`, or inside a hardware token that `mwctl` reaches over
PKCS#11) on first use; from then on it installs a payload only when the
commit is signed by that key with a strictly increasing version. The rules
and wire types live in `middleware::loader::trust`; the SHA-256 image
hashing and signature checks sit behind the `trust` cargo feature (no_std,
no heap: `sha2` 0.10.9 with `compress`, `ed25519-dalek` 2.2.0 verify only,
`p256` 0.13 `ecdsa` without default features); since O20 `sha2` and
`loader::sha256` are built without `trust` too, for the rpc reply cache. A pinned key is **Ed25519** (32
bytes) or **ECDSA P-256** (33 bytes, compressed SEC1) — see *Hardware-held
keys* below. Every base firmware enables it: the ESP base firmware for
every chip, the RP and RT1050 firmwares, and (E26) the ESP8266 firmware.

System keys (all integers little-endian; the full table, including the 0.3
keys, is in the `loader` module docs):

| key                 | request body                                  | response body |
|---------------------|-----------------------------------------------|---------------|
| `sys/trust/info`    | empty                                         | `[state u8][min_version u32][key 32 or 33, iff state != 0]`; state 0 Unclaimed, 1 Claimed, 2 Claimed with the re-key window open |
| `sys/trust/claim`   | `[public key 32 or 33]`                       | empty; `Denied` when claimed and the window is closed |
| `sys/loader/commit` | empty (unsigned) or `[version u32][signature 64]` | empty; `Denied` when the trust rules refuse it |

The signature is Ed25519 (RFC 8032) over the 54-byte message
`b"mw-payload-v1\0" || len u32 || version u32 || sha256(image)`; the device
hashes the image while the in-order chunks arrive. `HandlerError::Denied`
(wire code 5, gRPC `PERMISSION_DENIED`) is new in 0.4.

**Threat model.** The trust check protects the payload loader: once a key is
pinned, nobody without that key can install, replace or roll back a payload
over any transport, and an unsigned, badly signed or replayed upload leaves
the previous payload running. It does not protect the firmware itself:
without eFuse secure boot and flash encryption, anyone with the USB port can
reflash the base firmware (or the `trust` partition) through the ROM
bootloader, and anyone who can press the BOOT button can open the re-key
window and pin their own key — physical presence is the authority for
re-keying by design. Rollback and replay are prevented by
`version > min_version` (strictly), with `min_version` persisted before the
new image can boot, so a captured signed commit can be used at most once
and never after a newer one. Before the first claim the device trusts on
first use: it accepts any commit, signed or not, exactly as 0.3 did, and the
first claimant pins the key — claim a device before exposing it.

- [x] T1 The signed message, signed commit body, claim body and
  `sys/trust/info` encode and parse as specified; wrong lengths are
  `InvalidRequest` — `loader::trust::tests::signed_message_matches_golden_vector`,
  `commit_bodies_parse_and_encode`, `claim_bodies_must_be_32_bytes`,
  `trust_info_round_trips_every_state`; `loader::tests::commands_round_trip_through_parse`,
  `parse_rejects_bad_bodies_and_passes_app_keys`.
- [x] T2 The loader hashes the image (SHA-256) incrementally as chunks arrive
  and hands the digest and the commit's signature to the shell; the hash
  matches RustCrypto `Sha256` at every length and split —
  `loader::sha256::tests::known_answers`, `matches_sha2_at_every_length_and_split`,
  `equal_inputs_give_equal_states`; `loader::tests::commit_passes_digest_and_signature_through`.
- [x] T3 The golden vector `web/test/fixtures/trust-vector.json` reproduces
  in Rust: message, signature verification, commit body —
  `loader::trust::tests::crypto::golden_vector_verifies`; mwctl
  `sign::tests::golden_vector_commit_body_is_reproduced`,
  `golden_vector_file_matches_the_constants`; protocol-wasm
  `loader::tests::wire_helpers_match_the_golden_vector`,
  `signed_upload_of_the_golden_vector_installs_and_replay_is_denied`.
- [x] T4 A claim is accepted when Unclaimed or when the re-key window is
  open, stores the key and resets `min_version` to 0; otherwise `Denied`; a
  key that is not a curve point is `InvalidRequest` —
  `loader::trust::tests::crypto::claim_transitions`; firmware
  `dispatch::tests::trust::claim_on_unclaimed_pins_key_and_info_reports_it`,
  `reclaim_needs_the_rekey_window`.
- [x] T5 When Claimed, a commit is accepted only if signed by the pinned key
  over this image with `version > min_version`, and then raises
  `min_version`; unsigned, other key, altered version, other image or
  length, corrupt or non-canonical signature, replay and rollback are all
  `Denied` and the installed image stays —
  `loader::trust::tests::crypto::claimed_commit_denials`; firmware
  `dispatch::tests::trust::signed_commit_installs_and_raises_min_version`,
  `denied_commits_keep_the_installed_image`; mwctl
  `device::tests::unsigned_upload_to_a_claimed_device_is_denied`,
  `replayed_or_older_version_is_denied_and_keeps_the_image`. The trust
  store refuses to save a record that lowers `min_version` for the same
  key (`StoreError::Rollback`), and when an activation fails after its
  trust record was saved the shell adopts the record on flash, so RAM
  never trusts an older `min_version` than a reboot would —
  `trust_store::tests::saves_never_lower_min_version_for_the_same_key`.
- [x] T6 When Unclaimed every commit is accepted and any signature ignored
  (TOFU) — `loader::trust::tests::crypto::unclaimed_accepts_any_commit`;
  firmware `dispatch::tests::trust::unclaimed_device_accepts_unsigned_and_signed_commits`;
  mwctl `device::tests::unclaimed_device_accepts_signed_and_unsigned_commits`.
- [x] T7 Presence: the BOOT button held ≥ 3 s, pressed after boot (a pin
  held or stuck low from boot never fires; an unreadable pin counts as
  released), opens the re-key window for 60 s. The pin is read with the
  pull-up enabled; when a payload owns GPIO0 it counts only as an input
  with pull-up, so a payload that floats, pulls down, drives or reroutes
  the pin cannot fake a press —
  firmware `presence::tests::three_second_hold_after_release_fires_once`,
  `short_press_does_not_fire_and_release_resets`,
  `held_from_boot_never_fires_until_released`,
  `unreadable_pin_counts_as_released`, `second_press_fires_again`;
  `loader::trust::tests::window_opens_for_sixty_seconds`.
- [x] T8 The trust record (magic, format version, sequence, CRC-32) is
  written to the other of two sectors, so power loss at any flash operation
  leaves the old or the new record, never none —
  firmware `trust_store::tests::records_round_trip_and_reject_damage`,
  `blank_or_foreign_partition_is_unclaimed`,
  `saves_alternate_sectors_and_survive_reopen`,
  `power_loss_at_any_operation_keeps_old_or_new_record`,
  `newest_valid_record_wins_and_a_corrupt_one_falls_back`.
  Trust record format 2 (`firmware/src/trust_store.rs`, 60 bytes): magic
  `MWTR`, format `2`, state (0 Unclaimed, 1 Claimed), two zero bytes,
  sequence u32, `min_version` u32, public key 32, last accepted control
  counter u64 (O17), CRC-32 of bytes 0..56. Format 1 (52 bytes: the same
  without the counter, CRC-32 of bytes 0..48) still loads, with counter 0;
  the next save writes format 2 into the other sector, so the migration
  has the power-loss safety of any save and is never undone —
  `trust_store::tests::format_1_records_load_with_counter_zero_and_migrate_on_the_next_save`,
  `unknown_formats_and_an_unclaimed_record_with_a_counter_are_refused`,
  `saves_never_lower_the_control_counter_for_the_same_key`.
- [x] T9 A raised `min_version` reaches flash after the new image's CRC
  check and before its slot header, so the new image never boots with the
  old `min_version`; a failed save writes no header —
  firmware `store::tests::activate_with_runs_after_crc_and_before_header`.
- [x] T10 `HandlerError::Denied` is wire code 5 and round trips through the
  one-byte code and gRPC status —
  `transport::reqrep::tests::handler_error_codes_round_trip`,
  `grpc::status::tests::handler_errors_round_trip_through_codes`,
  `codes_map_back_to_handler_errors`.
- [x] T11 `trust` and `trust,serial` build for `thumbv6m-none-eabi` without
  std or cloud dependencies, and mwctl still enables no middleware feature —
  `scripts/check-features.sh`.
- [x] T12 `mwctl key new|pub`, `trust info|claim --key` and
  `upload --key [--version]` (default version: Unix seconds) —
  mwctl `cli::tests::parses_trust_key_and_signed_upload_commands`,
  `rejects_bad_trust_and_key_usage`; `plan::tests::signed_plan_ends_in_a_68_byte_commit_the_loader_passes_on`;
  `sign::tests::key_files_must_be_32_bytes`, `default_version_is_unix_seconds`;
  `device::tests::trust_info_round_trips_through_claim`,
  `second_claim_is_denied_with_an_explanation`,
  `claim_then_signed_upload_installs_and_raises_min_version`;
  `report::tests::trust_info_shows_state_version_and_key`.
- [x] T13 The browser simulator runs the real trust rules (claim, presence,
  signed commit) — protocol-wasm
  `loader::tests::unclaimed_accepts_unsigned_and_rekey_needs_presence`,
  `signed_upload_of_the_golden_vector_installs_and_replay_is_denied`.
- [ ] T14 On hardware (ESP32-S3): claim, signed upload, refusal of an
  unsigned and of a replayed upload with the previous payload still
  running, the trust record surviving reboot, and BOOT-held re-keying.
  Builds (`firmware/build.sh esp32s3`, `esp32`, `esp32c3`). Evidence so
  far (the over-the-air runs on an ESP32-S3, which claim over its
  USB-Serial-JTAG first): claim and a signed upload (O10), unsigned,
  stale and older versions refused (O11), a claimed trust record loading
  after a reflash and reboot (O19). Open: BOOT-held re-keying on a board.

#### Hardware-held keys (TK…)

Release signing keys live in hardware tokens, which sign ECDSA P-256 (a
TPM 2.0 has no Ed25519; neither do PIV cards). So the trust model has two
key kinds ([`KeyKind`]): Ed25519 and P-256. The wire is unchanged for
Ed25519 (a 32-byte claim, a 37-byte `sys/trust/info`), a P-256 key is 33
bytes on the wire (compressed SEC1, prefix 02/03; `sys/trust/info` is 38
bytes), and the length gives the kind. Both signatures are 64 bytes
(Ed25519 `R || S`; P-256 raw `r || s`, SHA-256 of the message), so
commit, control and firmware bodies are the same for both. A device
verifies with the **pinned** key's algorithm only: a signature never picks
its own.

The release key, `mw-release`, is a P-256 key generated inside the TPM 2.0
of the release workstation (Infineon SLB9672) through `tpm2-pkcs11`,
token `mw`, not extractable; its public half is `keys/mw-release.pub`
(wire form `02fd5072…7c654a`, SPKI SHA-256 `a0f52006…d45d`). mwctl signs
with it through any PKCS#11 module (`--pkcs11 mw-release`; module, token
and PIN from `PKCS11_MODULE`, `PKCS11_TOKEN`, `PKCS11_PIN` in the
environment or `~/.env`, never on a command line). A browser cannot reach
PKCS#11: the web app verifies and claims P-256 keys but signs only with its
own Ed25519 key, and tells the user to sign with mwctl when a device
trusts a hardware key.

- [x] TK1 Two key kinds in `loader::trust`: `PublicKey::{Ed25519, P256}`,
  claims of 32 or 33 bytes (anything else, an uncompressed or off-curve
  point included, is `InvalidRequest`), `TrustInfo` 37 or 38 bytes, one
  `verify_signature` dispatching on the pinned key (Ed25519
  `verify_strict`; P-256 rejects r or s of 0 or ≥ n; either S half is
  accepted, a version or counter stops replays), and `fw_ota` verifying
  firmware commits through it; `ControlOp` gains `FwReboot`, `FwConfirm`,
  `FwAbort` (3–5) — `loader::trust::tests`:
  `claim_bodies_are_32_byte_ed25519_or_33_byte_p256`,
  `trust_info_round_trips_every_state`, `key_kinds_round_trip_through_bytes`,
  `control_ops_have_fixed_codes_and_keys`, `crypto::p256_openssl_vector_verifies`
  (a vector made with OpenSSL 3, `web/test/fixtures/trust-vector-p256.json`),
  `crypto::p256_commit_denials` (unsigned, replay, rollback, other key,
  tampered image, bumped version, corrupt, zero and out-of-range
  signatures), `crypto::kinds_never_cross`, `crypto::p256_claim_needs_a_curve_point`;
  the Ed25519 tests unchanged.
- [x] TK2 Trust record format 3 (`firmware/src/trust_store.rs`, shared by
  the ESP, RP, RT1050 and ESP8266 firmwares): a kind byte and a 40-byte
  key slot (padding must be zero), 68 bytes; formats 1 and 2 load as
  Ed25519 and migrate on the next save with the save's power-loss safety —
  `trust_store::tests::format_2_records_load_as_ed25519_and_migrate_to_format_3`
  (every byte of a format-2 record checked, a cut at every flash operation
  of the migration, a re-key to P-256),
  `p256_records_round_trip_and_keep_their_padding_zero`, the format-1 and
  torn-write tests.
- [x] TK3 Cost per firmware, measured 2026-11-16. Code (P-256 / Ed25519
  symbols): RP2040 15.1 / 11.9 KB, RP2350 16.2 / 13.4 KB, RT1050 13.4 /
  9.0 KB, ESP32-C3 20.7 / 21.5 KB, ESP32 and ESP32-S3 28.0 / 24.1 KB,
  ESP8266 32.7 / 18.5 KB (in IROM; its static DRAM is unchanged: 2.9 KB
  rodata, no data or bss). No static RAM, no heap. Worst-case stack of one
  verify (`scripts/verify-stack/run.sh`: LLVM frame sizes over the call
  graph, no indirect calls on the path): P-256 4.4 KB on Cortex-M0+
  (RP2040), 4.6 KB on Cortex-M7 (RT1050), 4.3 KB on RV32IMC (ESP32-C3);
  Ed25519, which every firmware already ran, 7.7, 7.6 and 8.3 KB. The two
  algorithms are separate non-inlined functions, so P-256 never adds to
  the deepest stack a firmware already had. Xtensa is not measured (no
  stack-size section from its toolchain).
- [x] TK4 mwctl signs through a `Signer` (a seed file, or
  `pkcs11::Pkcs11Signer` with `cryptoki`, the module dlopen()ed at run
  time): `--pkcs11 <LABEL>` wherever `--key` is taken, `key new|pub
  --pkcs11`, `key init-token` (refuses unless exactly one token is
  uninitialised). The token's raw ECDSA signature is normalised to low S
  and verified against its public key before use; PINs are read into
  `AuthPin` from the environment or `~/.env` and appear in no argument,
  log line or error — mwctl `pkcs11::tests::softhsm_end_to_end` (SoftHSM2
  in a child test process: init, P-256 and Ed25519 key generation, label
  reuse refused, wrong PIN refused without the PIN in the error, payload
  commits, control requests and an RP2350 firmware update signed in the
  token and accepted by the device code; other key, tampered image and
  replays refused), `env_file_lines_are_read_by_name`,
  `public_keys_convert_to_the_device_wire_form`,
  `a_missing_pin_names_the_variable_only`;
  `sign::tests::p256_openssl_vector_verifies_on_the_host`;
  `cli::tests::pkcs11_keys_name_a_token_label`.
- [x] TK5 The release key exists in the TPM (2026-11-16): `mwctl key
  init-token mw` and `key new --pkcs11 mw-release` (random PINs written to
  `~/.env` by a script, mode 0600, never printed), `key pub --pkcs11
  mw-release` reads back the same key as `pkcs11-tool`'s SPKI export.
- [x] TK6 A release signed by the TPM key is accepted by a device, and
  the other-key, tampered and replay refusals hold, on hardware
  (2026-11-17, ESP32-S3 `e8:3d:c1:f6:0a:c8` on its USB-Serial-JTAG,
  firmware 0.6.0 with P-256, flashed with `--erase-parts
  nvs,payload,trust` after a full-flash backup): `trust claim --pkcs11
  mw-release` pinned the TPM key (`trust info`: `02fd5072…` (p256)); a
  TPM-signed `upload echo.wasm --version 100 --start` installed and ran;
  refused with `Denied`: unsigned, signed by another (Ed25519) key at 101,
  TPM-signed at 100 (replay) and 99 (older), a second claim; a corrupted
  chunk with a valid signature failed its CRC (`InvalidRequest`), the
  previous payload kept each time. A TPM-signed `blink.wasm` at 101
  installed; after a reset the key and `min_version` 101 were still
  pinned, blink autostarted (`app/blink/state` toggling), and the same
  upload at 101 was `Denied`. Still open: the EVKB (USB, LPUART, Zenoh)
  and the ESP-NOW path (no bridge attached), see ZN5 and the RT1050's
  *Known gaps*.
- [x] TK7 The web app parses 37- and 38-byte trust info, claims 33-byte
  keys and verifies P-256 signatures (WebCrypto ECDSA; the compressed key
  decompressed in `decompressP256`); a device pinned to a P-256 key
  refuses browser uploads with a message pointing to mwctl —
  `web/test/trust.test.ts` "P-256 pinned keys (hardware tokens)" (the
  OpenSSL vector, kinds never cross, off-curve points refused).
- [ ] TK8 Signed A/B firmware updates where the base firmware has none
  yet: ESP32 / S3 / C3 (`otadata` + `ota_0`/`ota_1`, the ESP app image
  format, the bootloader's rollback), RP2040 (`embassy-boot-rp`), ESP8266
  (a second-stage bootloader; go/no-go spike first). Not started: each
  touches its board's boot path, which the plan allows only after that
  board's recovery path (esptool, BOOTSEL / SWD) is proven on the board,
  and none of those boards was free on 2026-11-16. Since 2026-11-17 an
  ESP32-S3 runs the base firmware (its ROM download mode over
  USB-Serial-JTAG, the recovery path, works; its previous firmware is
  backed up), so the ESP32-S3 updater can start there. The shared pieces they will reuse are
  ready: `fw_ota` verifies both key kinds (TK1), mwctl signs with the TPM
  (TK4) and drives `fw update` over any endpoint, ESP-NOW included once
  the CLI's refusal is lifted for a board that has the updater.
- [x] TK9 Key management beyond signing: `tools/mw-key` (`just key`) puts
  any token key behind WebCrypto's `SubtleCrypto` — `generate_key`,
  `derive_key`, `import_key`, `export_key`, `wrap_key`, `unwrap_key`,
  `encrypt`, `decrypt`, `sign`, `verify`, synchronous (a browser backend
  would wrap them in `async`), with `CryptoKey` `type`, `algorithm`,
  `extractable` and `usages`. Algorithms (CNSA 1.0, TK10): ECDSA P-384
  (SHA-384), ECDH P-384, AES-256-GCM, AES-256-KW, HMAC-SHA-384,
  HKDF-SHA-384; keys of the older ones (P-256, Ed25519, AES-128, SHA-256)
  only verify, decrypt and unwrap.
  Two backends, `soft::SoftCrypto` (RustCrypto, zeroed on drop) and
  `pkcs11::Pkcs11Crypto` (`cryptoki`; `extractable` is `CKA_EXTRACTABLE`
  and `!CKA_SENSITIVE`, usages are the `CKA_SIGN`… flags, the algorithm
  also `CKA_ALLOWED_MECHANISMS`; ECDSA hashes on the host, normalises to
  low S and verifies before returning, as TK4), go through one set of
  checks (`rules`), so both refuse the same calls with the same
  DOMException names (`SyntaxError`, `InvalidAccessError`,
  `NotSupportedError`, `DataError`, `OperationError`). The CLI addresses
  token keys by label and takes its PINs as mwctl does; `delete` needs
  `--yes`, and `--force` for `mw-release`; `init-token` initialises only an
  uninitialised token — `tests/conformance.rs`: one suite over
  `T: SubtleCrypto` (RFC 6979 A.2.6, RFC 5903 8.2, RFC 4231, RFC 3394 4.6,
  GCM test case 14 and an HKDF-SHA-384 vector from `openssl kdf`; round
  trips, refusals) run on `SoftCrypto` and on SoftHSM2, plus interop (a
  signature, an ECDH secret and wrapped keys made in one backend and used
  in the other) and labelled token keys found, listed and deleted. SoftHSM
  2.6 lacks `CKM_HKDF_DERIVE` (HKDF is `NotSupportedError` there), refuses
  HMAC-SHA-384 keys shorter than 48 bytes (`NotSupportedError`), cannot
  `C_WrapKey` with AES-GCM (WebCrypto's export + `C_Encrypt` is used
  instead, so there an AES-GCM key with `wrapKey`/`unwrapKey` must also
  have `encrypt`/`decrypt`; a wrap-only one is `NotSupportedError`, never
  a key whose token flags allow more than its usages), and AES-KW-wraps a
  P-384 private key in its own 88-byte PKCS#8 where software refuses the
  185-byte one (not a multiple of 8). Token flags are exactly the key's
  usages and are read back as nothing more (`CKA_DERIVE` is `deriveKey`
  only). `--out` files are created new, mode 0600; `--overwrite` replaces
  one. Not run against the TPM.
- [x] TK10 CNSA 1.0 floor in `tools/mw-key`, after NSA's Cybersecurity
  Advisory of 2026-12-01 "Immediate Actions to Push Toward Post-Quantum
  Cryptography" (CNSA 1.0 the baseline until CNSA 2.0; flag curves other
  than P-384/P-521, EdDSA, and the like). One module, `suite`, holds the
  policy: `Suite::cnsa1()` / `DEFAULT_SUITE` maps a `Purpose` (sign,
  encrypt, wrap, agree, mac) to ECDSA P-384, AES-256-GCM, AES-256-KW, ECDH
  P-384, HMAC-SHA-384 (`Suite::generate` makes one with its default
  usages; the enrolment flow is to pick algorithms there), and
  `suite::deprecated` names what is below the floor: ECDSA/ECDH P-256,
  Ed25519, AES-128 (GCM, KW), SHA-256 for HMAC, HKDF and ECDSA. `rules`
  reads it and refuses, for both backends, with `NotSupportedError`
  "… deprecated: not in CNSA 1.0": generating, importing (raw, spki,
  pkcs8), deriving or unwrapping such a key; and, with a key that already
  exists (a token key made before, found by label), `sign`, `encrypt`,
  `wrapKey`, `deriveKey`, exporting private or secret material and being
  wrapped. Such a key may still `verify`, `decrypt`, `unwrapKey` into a
  CNSA 1.0 key and export its public key; listing and deleting are
  unaffected. No override. `mw-key generate LABEL` with no algorithm
  makes ECDSA P-384 (`--for PURPOSE` picks the purpose's default) and
  prints the algorithm chosen; deprecated names are refused by name. Moving
  to CNSA 2.0 (ML-DSA-87, ML-KEM-1024, LMS/XMSS) is a change to `suite`
  once tokens have it — `suite::tests`, `rules::tests`
  (`deprecated_algorithms_are_refused_before_anything_else`,
  `existing_deprecated_keys_only_verify_decrypt_and_unwrap`), `cli::tests`
  (`generate_without_an_algorithm_takes_the_cnsa1_default`,
  `deprecated_algorithms_are_refused_by_name`), and on `SoftCrypto` and
  SoftHSM2 `tests/conformance.rs` `defaults`, `deprecated_refused`,
  `deprecated_existing` (keys made below the policy by
  `test_support::import_deprecated_key`, feature `test-support`, tests
  only), `softhsm_deprecated_found_by_label` and the interop check that a
  token's P-256 key no longer signs while its old signatures verify.

### Identity: one flow for every key (ID…)

The mesh has exactly one way to get a credential, whatever holds it: a
board, an operator's machine, a router, a browser page, a release signer.

    authenticate -> keygen -> authorize -> sign -> install

1. **Authenticate.** OAuth 2.0 against `MW_AUTH_ISSUER` (OpenID Connect,
   Keycloak): the Device Authorization Grant (RFC 8628) on the command line
   and in the page (`mwctl auth`, `web/src/trust/oidc.ts`). No other
   sign-in exists; there is no default issuer (JC6).
2. **Keygen, automatic.** The caller names a purpose, never an algorithm or
   a backend. The key is made where it can never be read back, in the first
   store present: a PKCS#11 token (HSM, TPM 2.0 through `tpm2-pkcs11`,
   smart card) > the board's SecureChip > the browser's WebCrypto with
   `extractable: false`. A software key exists only in tests. The algorithm
   is `mw-key`'s suite for that purpose (TK10): CNSA 1.0 today (ECDSA and
   ECDH P-384, SHA-384, AES-256); the suite is the one place that changes
   for CNSA 2.0 (ML-DSA-87, ML-KEM-1024, LMS/XMSS for firmware).
3. **Authorize.** The admin server (`MW_ADMIN_URL`, `POST /api/enroll`)
   takes the bearer token and the CSR, and maps the token's role to a
   certificate profile. The mapping is configuration, not code: for each
   role, the profiles it may request; for each profile, its name rule, key
   usage and EKU, lifetime and issuing CA. Anything not listed is refused.
   Profiles: `node`, `tool`, `router` (today, `mwctl enroll`) and
   `code-signing` (new: payloads and firmware images).
4. **Sign.** The issuing CA certifies the CSR (`docs/pki-three-layer.md`).
   Only CSRs travel; the CSR is the proof of possession.
5. **Install.** The chain and the trust anchor are written beside the key
   (`cert`, `ca`, `serial`), as `mwctl enroll` does now.

A release is signed by a key enrolled with the `code-signing` profile, so
"who may sign software" is a role at the issuer, not a file on a disk
(`MW_HIL_KEY`) or a token label in an environment variable.

**Exceptions (triaged, per the NSA advisory of 2026-12-01).** Each is
listed with what holds it and what ends it; none is silent:

- The issuing CA (`zenoh-ca`, TPM) and the leaves are EC P-256 today, and
  `mw-pki` signs through `SecureChip`, which is P-256/SHA-256 only. Ends
  when the issuing CA and leaves are reissued on P-384.
- Boards whose secure element and whose payload signature format
  (`mw-payload-v1`: P-256 or Ed25519) cannot do P-384 stay on the format
  they have until a hardware refresh; their trust anchors are not
  reissued on a deprecated algorithm.

Requirements, in implementation order:

- [x] ID1 `mw-key` has the CNSA 1.0 suite and refuses deprecated
  algorithms (TK10).
- [ ] ID2 `mwctl enroll` needs no key argument: it finds the store (ID
  step 2), generates the key from the suite when the label is absent, and
  reuses it when present.
- [ ] ID3 The page's enrolment generates its key with WebCrypto
  `extractable: false` from the same suite (P-384 where the node accepts
  it; the P-256 payload key of a70194b is an exception above).
- [ ] ID4 The admin server's role -> profile mapping is a configuration
  file with a schema, tested for refusal of every unlisted combination.
- [ ] ID5 A `code-signing` profile, and `just push`/`mwctl fw` sign with an
  enrolled code-signing key instead of `MW_HIL_KEY`/`MW_HIL_PKCS11`.
- [ ] ID6 The issuing CA and leaves reissued on P-384 (the first exception
  closed); `mw-pki` signs P-384 through `mw-key`.

### A node trusts a code-signing CA, not one key (CS…)

Today a node pins one payload key at `sys/trust/claim` (`loader::trust`),
so every tool that deploys must hold *that* key: a file copied between
machines, a token passed around, or a browser key no other tool can use.
Here a node pins a **code-signing CA** instead, and accepts a commit or a
control request signed by any key that CA certified for code signing. The
CA certifies only keys enrolled through the identity flow (ID…), so OAuth
decides who may sign and the node verifies a signature chain without ever
talking to the issuer.

Each tool (`mwctl`, aluda, the admin UI, a page) logs in on its own,
generates its own key in its own store, enrols it with the `code-signing`
profile and signs with it. They share nothing but the issuer and the CA.

**CNSA 1.0 only.** Every signature in this section is ECDSA over P-384
with SHA-384, and every digest is SHA-384: the suite `mw-key` already has
(TK10, ID1). One algorithm, fixed by the pinned CA's kind, so a signature
still cannot choose its own algorithm.
CNSA 2.0 change point: LMS, see LM… (deferred).

Rejected, and why:

- **The OAuth token verified on the node.** A token says "this user signed
  in", not "this user approved this image": anything that holds it (the
  wsgw endpoint, a tool's process, a log) could replay it for any image
  while it is valid, which is the one thing wsgw must never be able to do.
  A key-bound token (DPoP, `cnf`) fixes that and is then a certificate
  with the issuer's key rotation, JSON and a clock added to the node.
- **RSA-3072**, also CNSA 1.0. A 384-byte signature on the commit and
  another in the certificate, with a 384-byte key in it, does not fit one
  1024-byte frame (`MAX_RAW_FRAME`), and a second algorithm would let a
  body choose which one is checked.
- **P-256 and Ed25519.** Not CNSA 1.0. The `mw-payload-v1` boards that use
  them are the existing exception (ID…); nothing new is built on them.
- **Pinning the offline root.** The node would verify three signatures per
  request (root → issuing CA → signer → message) and carry a second
  certificate. It pins the code-signing issuing CA; replacing that CA
  means re-claiming, with presence.

#### The certificate

A compact certificate, not X.509: a microcontroller verifies it with no
ASN.1 parser, and its bytes are what is signed.

| Field | Bytes | |
| --- | --- | --- |
| tag | 11 | `b"mw-cert-v1\0"` |
| profile | 1 | 1 = code-signing; anything else is refused |
| serial | 8 | u64 LE, unique per CA |
| not_before, not_after | 8 + 8 | Unix seconds, u64 LE |
| subject_len, subject | 1 + 0..64 | UTF-8, the enrolled name (`tool-<name>`) |
| subject key | 49 | P-384, SEC1 compressed |
| issuer key id | 48 | SHA-384 of the issuing CA's compressed key |
| signature | 96 | ECDSA P-384/SHA-384 over every byte above, raw `r ‖ s` |

230 to 294 bytes. The subject is asserted by the CA after an OAuth sign-in,
so an evidence record can name the operator as *issuer-authenticated and
node-verified*, where today the CN is only transport-asserted
(`aluda/docs/fleet-rung.md` §3.1).

#### What is signed, and the bodies

- Commit: `b"mw-payload-v2\0" ‖ len u32 LE ‖ version u32 LE ‖ sha384(image)`
  (70 bytes). The device hashes the image with SHA-384 while chunks stream
  in. Body: `version u32 ‖ signature 96 ‖ certificate`, at most 394 bytes.
- Control: `b"mw-control-v2\0" ‖ op u8 ‖ target 6 ‖ counter u64 LE`. Body:
  `counter u64 ‖ signature 96 ‖ certificate`, at most 398 bytes.
- Time: `b"mw-time-v1\0" ‖ now u64 LE` (see below). Body:
  `now u64 ‖ signature 96 ‖ certificate`.
- Claim: the CA's compressed key, 49 bytes. The length tells it from a v1
  claim (32 or 33).

All fit one frame with room for the link overhead, so no request is split.

#### Rules on the node

The trust record adds the CA key (kind P-384 CA) and `time_floor`, the
latest time the node has seen vouched for. A request is accepted only if:

1. the certificate's tag and profile are right, its issuer key id is
   SHA-384 of the pinned CA key, and the CA's signature verifies;
2. `not_before ≤ not_after`, and `not_after ≥ time_floor`: a certificate
   that expired before a time the node has already seen is refused;
3. where the node has authenticated time (a Linux node with NTS), also
   `not_before ≤ now ≤ not_after`;
4. the request's signature verifies with the certificate's subject key;
5. the existing replay rules hold: `version > min_version` for a commit,
   `counter` above the last accepted for a control request.

Then `time_floor = max(time_floor, not_before)`, persisted with the record
before the request takes effect. Any failure is `Denied`.

A node claimed with a CA refuses every v1 body: no downgrade. A node
claimed with a v1 key keeps the v1 rules unchanged.

#### Time without a clock

A microcontroller has no trusted clock, so it cannot ask "has this
certificate expired?". It can ask "did it expire before something I have
already seen?", which is what `time_floor` answers: every accepted
certificate's `not_before` moves the floor forward. An idle node's floor
does not move, though, so a leaked key keeps working on it until another
signer comes along. `sys/trust/time` closes that gap: any code-signing
certificate holder sends a signed `now`, and the node raises `time_floor`
to it, never lowering it. The fleet tool does this on every contact. A
`now` ahead of the true time can only make the node refuse valid
certificates early, which costs availability, not integrity, and
re-claiming fixes it.

#### Revocation

Code-signing certificates are short-lived: 24 hours by default, set per
profile in the issuer's mapping (ID4). Removing a user's role stops the
next issuance; their certificate stops working everywhere a time statement
or a newer certificate has reached. There is no revocation list on the
node.

#### On the host

- `mwctl enroll --profile code-signing` once per key; `mwctl` renews the
  certificate itself before it expires while the OAuth session is valid
  (`auth.json`), so an operator is not asked to sign in daily.
- `MW_SIGNER` names the enrolled key; the certificate is read from beside
  it (`cert`, as `enroll` writes it). The UX stays "name the signer once".
- Keys are generated where they cannot be read back (ID step 2). P-384 is
  required of the store: WebCrypto has it; PKCS#11 tokens and TPMs must be
  checked (`tpm2_getcap ecc-curves`), since TPM 2.0 makes only P-256
  mandatory. A store without P-384 cannot hold a code-signing key.
- The code-signing issuing CA is P-384, separate from the mesh TLS issuing
  CA, so a mesh leaf can never be a code-signing certificate. It lives in
  an HSM or a TPM that has P-384; the offline root (already P-384) signs it.

#### Costs

- Two P-384 verifications per commit and per control request, on every
  firmware: RP2350, ESP32 family, nRF52833, STM32G0B1, i.MX RT1050. They
  must be measured (CS10). A board whose figure misses the budget is
  listed as an exception here, not silently slow.
- SHA-384 of the image on every board, replacing SHA-256 for v2.
- The trust record grows by the CA key and `time_floor`.

Requirements, in implementation order:

- [ ] CS1 `mw-cert-v1`: encode, decode, sign and verify in `loader::trust`
  (no_std), with a golden vector shared with the browser and `mw-key`.
- [ ] CS2 The node rules above (`TrustState::claim_ca`, `accept_commit_v2`,
  `accept_control_v2`, `accept_time`), each refusal tested, including a
  v1 body on a CA-claimed node, a certificate under `time_floor`, a
  certificate from another CA and a non-code-signing profile.
- [ ] CS3 Streaming SHA-384 of the image in the loader for v2 commits.
- [ ] CS4 The trust record carries the CA kind and `time_floor`, persisted
  before acting, on every firmware.
- [ ] CS5 The admin server issues `mw-cert-v1` for the `code-signing`
  profile (ID5) from a P-384 code-signing issuing CA, lifetime from the
  profile mapping (ID4).
- [ ] CS6 `mwctl trust claim --ca <CERT|KEY>` pins the code-signing CA;
  `mwctl` signs v2 commits and controls with `MW_SIGNER` plus its
  certificate, and renews the certificate before expiry.
- [ ] CS7 `sys/trust/time`; `mwctl` and aluda send it on every contact
  with a claimed v2 node.
- [ ] CS8 The page signs v2 with a WebCrypto P-384 key (`extractable:
  false`) and its own enrolled certificate.
- [ ] CS9 `sys/trust/info` reports the pinned CA, `time_floor` and the
  last accepted certificate's subject and serial, for evidence records.
- [ ] CS10 P-384 verification time measured on each firmware; budget 2 s
  per request on the slowest supported board.
- [ ] CS11 aluda's evidence record names the signer as the certificate's
  subject and serial, verified by the node (CS9), not tool-asserted.

### CNSA 1.0 along the signal path (CN…)

An audit of every place the path from a microcontroller's reset vector to
an operator's browser authenticates or encrypts something, bottom-up, and
what each needs for CNSA 1.0 (ECDSA and ECDH P-384, SHA-384, AES-256-GCM)
and TLS 1.3 only. On TLS that means one cipher suite,
`TLS_AES_256_GCM_SHA384`, one group, `secp384r1`, and one signature scheme,
`ecdsa_secp384r1_sha384`. Payloads, control requests and certificates are
already specified on CNSA 1.0 (CS…, ID…); this section lists the rest and
cross-references those instead of repeating them.

**Firmware images are ECDSA P-384 / SHA-384 too**, signed by a release
key (CN6) in an `mw-firmware-v2` trailer whose `alg` byte leaves room for
another kind later (CN3). What does not fit is the bootloader:

- A P-384 verifier does not fit a small bootloader. Measured: a
  `thumbv7em-none-eabihf` binary that verifies one ECDSA P-384/SHA-384
  signature with `p384` 0.13.1 has 113 528 bytes of `.text` at
  `opt-level = "z"` (the largest functions are `fiat_p384_scalar_mul` and
  `fiat_p384_mul`); SHA-384 alone is about 12 KiB, and the builds measured
  in the audit came to about 111–154 KB of `.text` for verify plus
  SHA-384. The nRF52 bootloader is 6 776 bytes of `.text` today, in a
  16 KiB region; the STM32G0B1 (`stm32g0b1cb`) has 128 KiB of flash in all.
- So the **application** verifies the signature, before commit, as
  `fw_ota` does today, and writes a **commit record** naming the image's
  digest only after the signature verified. The bootloader checks at every
  boot only that the slot's digest matches that record (CN5): integrity,
  and "only an image that passed verification gets a record".
- What the record does not protect: anyone who can write flash writes an
  image and a record alike, through SWD, DFU or BOOTSEL (the table below),
  and so can code running in the application. That is the same physical
  boundary as NF…, not a second one.
- Where a board has room (the RP2350's slots, the i.MX RT1050's flash; the
  nRF52 only if its bootloader region is grown and that is judged worth
  the application space), `mw-boot` also verifies the P-384 trailer at
  every boot. That is a per-board requirement, decided on the size
  measured in CN2.

Everything here is CNSA 1.0: payloads, control requests, time statements,
certificates (CS…) and firmware (CN3, CN6) are ECDSA P-384/SHA-384. The
CNSA 2.0 change points are LMS (or XMSS) for software and firmware signing,
a new `alg` kind in the same trailer and bodies (LM…, deferred), and
ML-DSA-87 for the rest, made in `mw-key`'s suite (ID step 2).

#### The root of trust without fuses

NF… forbids every fuse and OTP write, and every ROM-enforced secure boot
here needs one: the RP2350 bootrom checks a signature only against a key
hash in OTP (`BOOTKEY`) with secure boot enabled in OTP; ESP32 Secure Boot
v2 keeps its key digest in eFuse; i.MX RT HAB keeps the SRK hash in fuses;
the STM32G0's securable area and RDP level 2 are option bytes (NF5). So no
boot ROM here verifies anything, and the **first mutable stage is the root
of trust**: `mw-boot` (CN4) on every board, and the boot ROM's image check
only for integrity. Where `mw-boot` has no P-384 verifier, it trusts the
commit record the verifying application wrote (CN5), so the root there is
`mw-boot` plus the application that wrote the record.

That root is only as good as physical access control to the paths that
replace it, all of which stay open:

| Board | Path that bypasses `mw-boot` | Needs |
| --- | --- | --- |
| micro:bit v2 (nRF52833) | SWD through the DAPLink, on the same USB cable as the VCOM (`0d28:0204`, probe-rs) | the USB port |
| RP2350 | BOOTSEL (USB mass storage, PICOBOOT), SWD | the button or the debug pins |
| STM32G0B1 | the ROM bootloader's USB DFU (BOOT0 / `nBOOT` selection), SWD | the BOOT pin or the debug pins |
| i.MX RT1050 | the serial downloader (BOOT_MODE pins), SWD/JTAG | the pins |
| ESP32 family | ROM UART download mode (only an eFuse disables it) | the UART and the strapping pin |

Classification under NF:

- **nRF52 UICR** (APPROTECT, the protection of the bootloader's pages) is
  not OTP: `ERASEALL` through the CTRL-AP clears it together with all
  flash. NF does not forbid it; this design does not write it either
  (`bootloader-nrf52` never writes UICR, `lib.rs:17`). A lock that a full
  erase removes protects secrets against readout, but the same erase lets
  the bootloader be replaced, so it adds nothing to the root. The ACL
  peripheral, set by `mw-boot` at every reset and volatile, is allowed: it
  keeps the *application* from rewriting the bootloader's pages (CN7).
- **STM32 option bytes** are flash-backed and rewritable, except RDP
  level 2, which is permanent. NF5 forbids writing them at all, and this
  section keeps that: no WRP over `mw-boot`.
- **Flash anti-rollback.** The version floor lives in flash (the update
  record), so someone with physical access can roll a board back by
  rewriting it. Over the mesh, rollback stays refused.

What can be claimed, and what cannot:

- Yes: **"every firmware image is ECDSA P-384-verified before commit,
  and checked against its commit record at every boot"** (and
  signature-verified at every boot on the boards CN2 lists);
  **"authenticated updates"** over every link; **"no downgrade over the
  mesh"**; payloads and control requests authenticated by a code-signing
  CA (CS…).
- No: **"secure boot"**, "hardware root of trust", "tamper-resistant",
  "rollback protection" against someone holding the board. Anyone with the
  paths in the table above can run any code, including a different
  `mw-boot` with a different pinned key.

#### The layers, bottom-up

| # | Layer | Today | CNSA 1.0 / TLS 1.3 | Gap |
| --- | --- | --- | --- | --- |
| 1 | Boot ROM, first stage | RP2350 bootrom A/B + TBYB, no signature; nRF52 own bootloader, unsigned; STM32 ROM DFU; RT1050 ROM → `imxrt-boot`; ESP ROM → esp-idf second stage; ESP8266 ROM | not applicable (no ROM verification without fuses) | no common bootloader; none verifies a signature |
| 2 | Firmware image | `fw_ota` commit: Ed25519 or P-256 over `mw-firmware-v1` with SHA-256; boot-time checks are SHA-256 integrity only (nRF52, RT1050) | no | signature at commit only, not at boot; not on nRF52, STM32, ESP |
| 3 | Payloads | `loader::trust` `mw-payload-v1`: Ed25519 / P-256, SHA-256 | no | CS1–CS4 |
| 4 | MCU links | serial/UDP: CRC only; ESP-NOW `encrypt: false`; `mtls_lite` TLS 1.3 `TLS_AES_128_GCM_SHA256`, ECDHE P-256, CertificateVerify P-256 | TLS 1.3 yes; CNSA no | suite, group, scheme (CN13, CN14) |
| 5 | Gateway, posix node, KD240 | zenoh `tls/` client with mTLS; sshd OpenSSH defaults; `timesyncd` NTP | TLS 1.3 yes; CNSA no; SSH no | provider (CN15), sshd (CN19), NTS (CN20) |
| 6 | Zenoh router, mesh TLS | `zenoh-link-tls` 1.10.1: TLS 1.3 only with mTLS; ring defaults (AES-128, ChaCha20, X25519); leaves P-256; plaintext `tcp/0.0.0.0:7447` in `deploy/zenoh` | partly | provider (CN15, CN16), listeners (CN17), ID6 |
| 7 | wsbridge, wsgw, browser | wsbridge rustls safe defaults + `tls12`; wsgw behind an ingress; page signs with P-256 / Ed25519, key backup PBKDF2-HMAC-SHA-256 | no | CN18, CN21, CN22, CS8 |
| 8 | Host tools, PKI | `mw-key` CNSA 1.0; `mwctl` PKCS#11 P-256 / Ed25519 only; `mw-pki` root P-384, issuing CA P-256 | partly | ID2, ID5, ID6, CS6, CN6 |

**1. Boot ROM and first stage.** Per board, today:

- RP2350 (`firmware-rp`): the bootrom picks partition A or B from the
  partition table and runs the image with try-before-you-buy
  (`fw_ota::picobin`, `firmware-rp/src/ota`). No second stage. Without OTP
  secure boot the bootrom verifies no signature; an image may carry a
  SHA-256 hash, which is integrity only.
- nRF52833 (`bootloader-nrf52`, 16 KiB at `0x0`): jumps to `0x4000`, or,
  with button A held or an invalid vector table, reflashes over the VCOM
  UART. The `MWFW` header's CRC-32 protects the header, SHA-256 the image
  (`lib.rs:36–53`, `parse_header`, `digest_matches`); there is no
  signature, so the reflash path is authenticated only by the button.
- STM32G0B1 (`firmware-stm32`, `stm32g0b1cb`: 128 KiB flash): the
  application is linked at `0x0800_0000` (embassy `memory-x`); updates
  are the ROM's USB DFU (`just provision-stm32-dfu`). No `fw_ota`, no
  `trust`.
- i.MX RT1050 (`firmware-imxrt`): the ROM boots `imxrt-boot` from block 0
  (`boot_header`), which copies a slot into SDRAM and checks its SHA-256
  (`ab::header::check_copy`) before jumping. Integrity only.
- ESP32 family (`firmware/`): ROM → esp-idf's second stage
  (`esp-bootloader-esp-idf` 0.6, Secure Boot v2 off) → the app. No
  `fw_ota`; flashing is espflash over the ROM's download mode.
- ESP8266 (`firmware-esp8266`): ROM → image; download mode. Out of scope
  for CN (no secure storage, no room): it stays an unauthenticated-boot
  board, listed here.

Fix: one bootloader, `mw-boot`, checking the commit record at every boot
and, where the board has room, the P-384 signature (CN3–CN11).

**2. Firmware image.** `fw_ota` (`src/fw_ota.rs:46–88`): `sys/fw/begin`
carries `[len][version][sha256 32]`; `sys/fw/commit` carries an Ed25519
signature by the pinned payload key over the 64-byte
`b"mw-firmware-v1\0" ‖ len ‖ version ‖ slot ‖ node id 8 ‖ sha256`
(`fw_ota::wire::signed_message`, `MESSAGE_LEN` 64), or a release
certificate (`loader::release`, `mw-release-v1`, SHA-256) signed by the
same key. An unclaimed device accepts any commit (trust on first use). The
signature is checked once, at commit; nothing checks it at boot, so an
image written over SWD or by a bug runs. Neither algorithm is CNSA.

Fix: `mw-firmware-v2`, an ECDSA P-384/SHA-384 signature by the release
key in the image's trailer, verified by the application before commit; at
every boot the commit record, and the signature on boards with room (CN3,
CN5, CN2).

**3. Payloads.** `loader::trust` (`src/loader/trust.rs:13–117`):
`mw-payload-v1` and `mw-control-v1`, Ed25519 or P-256 (`KeyKind`),
SHA-256. Not CNSA. Fixed by CS1–CS4 (P-384 code-signing CA,
`mw-payload-v2`, streaming SHA-384); the verification cost is CS10. No new
requirement here.

**4. MCU links.**

- Serial (`serial::frame`, COBS) and UDP (`src/udp.rs`, one frame per
  datagram): CRC-16/CCITT for errors, no authentication or encryption.
- ESP-NOW: peers are added with `encrypt: false`, `lmk: None`
  (`firmware/src/shell/radio.rs:302–304`). Its CCMP would be AES-128 with
  a shared key, which is not CNSA, so it stays off.
- BLE: no pairing or link encryption is used.

These links carry no secret and grant no authority: a claimed node acts on
`sys/fw`, `sys/payload` and control keys only with a signature (layer 2,
CS…), whatever link it came over. That is the claim, and the only one:
**authenticated, not confidential**. A link that needs confidentiality uses
`mtls_lite`.

`mtls_lite` (`src/mtls_lite/tls.rs`, feature `mtls-lite`, no firmware
enables it yet): embedded-tls 0.19.0, TLS 1.3 only, `pub type Suite =
Aes128GcmSha256` (`tls.rs:44`), CertificateVerify by the `SecureChip` as
`EcdsaSecp256r1Sha256` (`tls.rs:118–176`). The chain check already
verifies a P-384 anchor (`x509.rs:18`, `:260`; the feature enables
`embedded-tls?/p384`). What embedded-tls 0.19.0 has:

- `Aes256GcmSha384` (`config.rs:54`, `Hash = Sha384`): the CNSA suite is
  a type swap.
- `SignatureScheme::EcdsaSecp384r1Sha384` (`signature_algorithms.rs:19`)
  and its verification behind the `p384` feature (`pki.rs:185`); the
  provider's signer returns any scheme (`CryptoProvider::signer`).
- **Not** P-384 key exchange: the ephemeral key is `p256::ecdh::
  EphemeralSecret` (`handshake/client_hello.rs:6`, `:52`), the key share
  is hard-coded `NamedGroup::Secp256r1` (`client_hello.rs:113`) and the
  shared secret is P-256 (`server_hello.rs:10`). `NamedGroup::Secp384r1`
  exists only as a code point.

Fix: CN13 (suite and scheme), CN14 (a P-384 key share in embedded-tls).
The board key on P-384 needs a P-384 `SecureChip` (ID6, the first
exception).

**5. Gateway, posix node, KD240.** `gateway` and `mw-posix-node` speak
zenoh over `tls/` with `enable_mtls=true;verify_name_on_connect=true`
(`zenoh::ClientTls`, `src/zenoh.rs:337`, `:445`), so layer 6 applies to
them. The KD240 image adds:

- sshd with key-only login (`nix/common/ssh.nix`) on OpenSSH's default
  algorithms (curve25519, ChaCha20-Poly1305, AES-128, Ed25519): not CNSA.
- `services.timesyncd.enable = true` (`nix/kd240.nix:99`): unauthenticated
  NTP, so CS rule 3 (certificate dates against authenticated time) is not
  available on the KD240 today.
- Istio (`grpc::istio`): plaintext h2c to the sidecar (I5); mesh mTLS is
  Envoy's, with Istio's default minimum TLS 1.2.

Fix: CN15, CN19, CN20, CN23.

**6. Zenoh router and mesh TLS.** `deploy/zenoh/mtls/zenohd.json5`
listens on `tls/0.0.0.0:7447` with `enable_mtls: true`. `zenoh-link-tls`
1.10.1 then builds `ServerConfig::builder_with_protocol_versions(&[&TLS13])`
(`utils.rs:244`) and the client likewise (`:405`), so TLS 1.3 only. It
does not restrict suites or groups: it installs ring's default provider
(`utils.rs:229`), which offers AES-128-GCM, AES-256-GCM, ChaCha20-Poly1305
and X25519, secp256r1, secp384r1. Without mTLS it uses
`ServerConfig::builder()` (TLS 1.2 and 1.3). The install ignores an
already-installed provider (`utils.rs:233–236`), so a process that installs
a CNSA provider first gets it on every zenoh TLS link. Leaves and the
issuing CA are P-256 (ID6). `deploy/zenoh/config.json5:6` and
`deploy/zenoh/zenohd.yaml:28` listen on plaintext `tcp/0.0.0.0:7447`.

Fix: CN15 (in-process), CN16 (the router binary, with ZK2's fork), CN17
(no plaintext listener off loopback), ID6.

**7. wsbridge, wsgw, browser.** `zenoh::wsbridge::connector`
(`src/zenoh/wsbridge.rs:207–219`): ring's default provider and
`with_safe_default_protocol_versions()`, with `tokio-rustls` built with
`tls12` (`Cargo.toml:138`, dev `:181`), so TLS 1.2 and every default suite
are accepted. `mw-wsgw` listens on loopback behind an ingress that
terminates the browser's TLS (`docs/wsgw.md`), and calls the issuer with
`reqwest` (`rustls`, `wsgw/Cargo.toml:38`). The page signs payloads with
P-256 or Ed25519 (`web/src/trust/crypto.ts:39–44`, SHA-256) and wraps its
key backup in AES-256-GCM under PBKDF2-HMAC-**SHA-256** (`crypto.ts:17–19`).

Fix: CN18 (wsbridge), CN21 (ingress), CN22 (backup KDF), CS8 and ID3 (page
signing key).

**8. Host tools and PKI.**

- `mw-key`: CNSA 1.0 suite (`tools/mw-key/src/suite.rs:88–99`): met (ID1).
- `mwctl` PKCS#11 signing: P-256 or Ed25519 only; a P-384 key is refused
  (`tools/mwctl/src/pkcs11.rs:221–223`, test `:631–632`). Fixed by CS6/ID5.
- `mw-pki`: offline root P-384 (`PKCS_ECDSA_P384_SHA384`); issuing CA and
  leaves P-256 through `SecureChip` (`tools/mw-pki/src/main.rs:93`). ID6.
- Enrolment (`mwctl enroll`, `auth`): `reqwest` with its default rustls
  provider and versions. CN18 covers it.
- Firmware signing: new, a P-384 release key (CN6).

#### Requirements, in implementation order

Starting at the bootloader. Each is closed by a test named beside it.

- [ ] CN1 One ECDSA P-384/SHA-384 verify-only function (no_std, no
  allocation, no unsafe) over `(key, message, signature)` with streaming
  SHA-384, shared by `loader::trust` (CS1, CS2) and `mw-boot`, so the
  bootloader links the same code, not a second copy. Its vectors and
  refusals are CS1's and CS2's, not repeated; CN3 adds the trailer's.
- [ ] CN2 Size and time per board, for the RP2350, nRF52833, STM32G0B1,
  i.MX RT1050 and ESP32 family: `.text` of CN1 in a bootloader build and
  in the application, and the time to verify one CN3 trailer. Verify time
  per request is CS10's measurement, recorded once for both. The figures
  fix, per board, whether `mw-boot` verifies at boot (CN5) and whether
  the STM32G0B1 can hold an application verifier (CN9); both are written
  here.
- [ ] CN3 `mw-firmware-v2`: an image trailer `b"mw-firmware-v2\0" ‖ alg
  u8 ‖ len u32 LE ‖ version u32 LE ‖ chip u32 LE ‖ sha384(image) ‖
  signature`, the signature over everything before it. `alg` 1 is ECDSA
  P-384/SHA-384, raw `r ‖ s`, 96 bytes (a 172-byte trailer); every other
  value is refused (2 is reserved for HSS/LMS, LM…). Encode, decode and
  verify on the host and the device, one golden vector shared with
  `mwctl`.
- [ ] CN4 `mw-boot`: one no_std crate holding the boot decision extracted
  from `fw_ota::record`/`machine`, `firmware-imxrt`'s `ab::boot` and
  `bootloader-nrf52`'s, behind a board seam (flash read/write/erase,
  watchdog, reset cause, jump). The existing decision and power-cut tests
  (RT6, RT8, the nRF52 crate's) run against it unchanged.
- [ ] CN5 Commit record and boot check. `fw_ota` verifies the slot's CN3
  trailer against the release key (CN6) before commit and only then
  writes the commit record `slot ‖ len ‖ version ‖ digest`, persisted
  before the commit takes effect; it stops accepting v1 commits on a
  `mw-boot` board. The digest is SHA-256 of the image (the hash the
  bootloaders already have, in hardware on the RP2350 and RT1050), or
  SHA-384 on a board that verifies at boot; it is an integrity check, not
  a CNSA claim. `mw-boot` hashes the chosen slot before every jump and
  boots it only if the digest matches its record; on a board CN2 lists as
  verifying at boot it also verifies the trailer. A failure falls back to
  the other slot, else stays in update mode. Tested with a valid, a
  corrupted, a foreign-key and an unrecorded image.
- [ ] CN6 Release signer: an ECDSA P-384 key labelled `mw-release`,
  generated in an HSM or PKCS#11 token (ID step 2) at `mw-pki`'s ceremony;
  `mwctl fw sign` signs CN3 trailers through PKCS#11 (P-384 there comes
  with CS6/ID5). ECDSA keeps no signer state. The public key is compiled
  into `fw_ota` and `mw-boot`. Tested: a round trip against CN3's vector,
  and a P-256 or Ed25519 key refused.
- [ ] CN7 nRF52 port: `bootloader-nrf52` runs `mw-boot` in its 16 KiB
  region with the commit-record check (SHA-256, as today). It verifies no
  signature unless CN2's figure and the application space given up make
  growing the region worth it, decided here. The UART reflash path stays
  a physical path (button A), like SWD in the table above. It sets the
  ACL write protection over its own pages at every reset and still never
  writes UICR.
- [ ] CN8 i.MX RT port: `imxrt-boot` runs `mw-boot`, which verifies the
  P-384 trailer at every boot (size and time from CN2); the record's
  SHA-256 by the DCP.
- [ ] CN9 STM32G0B1 port: `mw-boot` at `0x0800_0000` with the
  commit-record check, the application above it, within the 128 KiB of the
  `stm32g0b1cb`; `fw_ota` on the application only if CN2 shows the
  verifier and the application fit a slot, otherwise the board has no
  firmware update over the mesh and is listed here as an exception. ROM
  DFU stays a physical bypass (table above); no option byte is written
  (NF5).
- [ ] CN10 RP2350 port: the bootrom chain-loads `mw-boot` from its
  partition (`rom_chain_image`); the A/B choice and try-before-you-buy
  move into `mw-boot`, which verifies the P-384 trailer at every boot
  (size and time from CN2). NF4 holds: no image carries an OTP rollback
  version.
- [ ] CN11 ESP32 family: a Rust second stage running `mw-boot` replaces
  esp-idf's, with the commit-record check, and the P-384 trailer at boot
  only if CN2 shows it fits the second stage's region; last, after
  CN7–CN10. ESP8266 is excluded.
- [ ] CN12 `mwctl`/`mw-release` produce only CN3 images for a `mw-boot`
  board and refuse a v1 commit for one.
- [ ] CN13 `mtls_lite` on `Aes256GcmSha384` and
  `EcdsaSecp384r1Sha384` for its CertificateVerify, refusing any other
  suite or scheme from the router; tested against a rustls server offering
  only AES-128. The board's P-384 key waits for ID6.
- [ ] CN14 P-384 key share in embedded-tls (ephemeral key, key share and
  shared secret generic over the group), proposed upstream, a pinned fork
  in `[patch.crates-io]` until merged; `mtls_lite` offers `secp384r1`
  only. Tested by a handshake with a rustls server restricted to
  `secp384r1`.
- [ ] CN15 One CNSA rustls provider in `middleware` (ring:
  `TLS13_AES_256_GCM_SHA384`, `SECP384R1`, ECDSA P-384/SHA-384 verification),
  installed with `install_default` before zenoh opens in `gateway`,
  `mw-posix-node`, `mw-wsgw` and `mwctl`. Tested: a session to a router
  offering only AES-128 or X25519 fails.
- [ ] CN16 The router uses the same provider: built from this repository
  on ZK2's `zenoh-link-tls` fork, which also makes a router without mTLS
  TLS 1.3 only.
- [ ] CN17 No zenoh listener on a non-loopback `tcp/`, `udp/` or `ws/`
  locator in `deploy/` or `nix/` (`deploy/zenoh/config.json5`,
  `zenohd.yaml` fixed); WS sits behind CN21.
- [ ] CN18 `wsbridge` and every `reqwest` client (`mwctl auth`, `enroll`,
  `mw-wsgw`) use the CN15 provider with TLS 1.3 only; the `tls12` feature
  of `tokio-rustls` is removed from `Cargo.toml`. Tested: a TLS 1.2-only
  server is refused.
- [ ] CN19 KD240 and every appliance image: sshd with `Ciphers
  aes256-gcm@openssh.com`, `KexAlgorithms ecdh-sha2-nistp384`, host and
  user keys `ecdsa-sha2-nistp384` (`nix/common/ssh.nix`, a NixOS test
  that `ssh -Q`-negotiates nothing else).
- [ ] CN20 KD240: chrony with NTS instead of `timesyncd`, so CS rule 3
  applies on Linux nodes.
- [ ] CN21 The wsgw ingress: TLS 1.3 minimum, curves `secp384r1`, an ECDSA
  P-384 certificate. If the ingress cannot exclude
  `TLS_AES_128_GCM_SHA256` or ChaCha20 for TLS 1.3 (Go's `crypto/tls`
  cannot), that is listed here as an exception with its end.
- [ ] CN22 The page's key backup: PBKDF2-HMAC-SHA-384 for new files;
  version 1 files still open.
- [ ] CN23 Istio mesh mTLS: `minProtocolVersion: TLSV1_3` and ECDH curve
  P-384 in the mesh configuration shipped here.
- [ ] CN24 CI guard `scripts/check-tls.sh`: lists every TLS configuration
  site (rustls and embedded-tls builders, `tokio-rustls`/`reqwest`
  features, zenoh endpoints and listeners, sshd and ingress settings) and
  fails on `tls12`, `with_safe_default_protocol_versions`, a rustls
  builder without the CN15 provider, `Aes128GcmSha256`, a non-loopback
  plaintext listener or a site not on the list. Checked against planted
  violations, as NF1.

### Every node-checked signature is LMS (LM…) — deferred

**Deferred (2026-12-09) to the CNSA 2.0 transition: not the plan, not
built now.** CNSA 2.0 requires software and firmware signing on LMS/XMSS
(or ML-DSA) by 2030. The current design is CNSA 1.0: payloads, control
requests and certificates on operators' ECDSA P-384 hardware keys under a
code-signing CA (CS…), and firmware on a P-384 release key (CN3, CN6).
This section is the backlog for that transition, kept so it starts from a
reviewed design; its requirements are backlog, not open work, and CS…
stands until it is un-deferred. It is un-deferred when any of these holds:

- a customer or contract sets a CNSA 2.0 deadline for software or
  firmware signing that the P-384 design cannot meet;
- a board's ROM or bootloader size forces a hash-only verifier where
  verification at boot is required and P-384 does not fit (CN2);
- the HSM selected for signing has PKCS#11 3.1 `CKM_HSS`, so the signing
  service below costs little to stand up.

The LMS-only parts of CN's first draft (the LMS verifier, its size spike,
the stateful firmware signer) are folded in here, as LM1 and LM11.

The earlier decision (2026-12-09, now deferred): "update all to LMS, or
fall back to XMSS if any needs are found". This section is the
recommended reading of it, written down for review: **every signature a
node verifies is HSS/LMS** (RFC 8554,
NIST SP 800-208): firmware images (CN3), payload commits, control requests
(`sys/payload/start|stop`, `sys/fw/reboot|confirm|abort`,
`sys/os/reboot|confirm|abort`), bindings (BD2) and release certificates
(UP, OS1). Built, it would supersede CS… for all of them. No XMSS need
has been found; the conditions that would switch are listed below, and
the switch is a parameter, not a protocol change.

LMS is stateful: a leaf (`q`) that signs twice breaks the key. A TPM, a
PKCS#11 smart card and WebCrypto cannot hold an LMS key, and a key file
per operator would be both the copied-key problem CS set out to end and a
leaf reused by every backup restore. So **operators hold no signing key**.
One **signing service**, `mw-signer`, holds the HSS private keys in an HSM;
`mwctl`, aluda and the page each sign in on their own (ID step 1) and ask
it for a signature over one exact request. Who may ask for what is the
role → profile mapping (ID4), and every signature is logged.

#### What a node verifies

| Signature | Today | Under LM | Key |
| --- | --- | --- | --- |
| Firmware image | `mw-firmware-v1`, Ed25519/P-256, at commit | CN3 trailer, at commit and every boot | release |
| Linux root, release certificate | `mw-release-v1`, SHA-256, root key | `mw-release-v2`, the same trailer rule | release |
| Payload commit | `mw-payload-v1`, Ed25519/P-256 | `mw-payload-v3` | operations |
| Control request | `mw-control-v1` | `mw-control-v3` | operations |
| Binding | `mw-binding-v1` | `mw-binding-v2` | operations |
| Time statement | CS7 (not built) | none | — |

Two HSS keys, so the online HSM that signs a thousand control requests a
day cannot sign firmware:

- **release**: firmware, Linux roots, release certificates. Compiled into
  `mw-boot` (CN5) and the updates channel; low volume.
- **operations**: payload commits, control requests, bindings. Pinned at
  `sys/trust/claim` with presence, as the payload key is today.

A release signature is fleet-wide by necessity (`mw-boot` checks it at
every boot, with no node to name). What makes it run on one node is a
node-bound control request (`fw/reboot`, `fw/confirm`, `os/reboot`) naming
the image's digest, so a staged release image is inert until an operator
asks the service to activate it on that node.

#### The signing service

- **Sign-in.** OAuth 2.0 against `MW_AUTH_ISSUER` (ID step 1), access token
  with the audience `mw-signer`, over TLS 1.3 with the CN15 suite. Each
  tool has its own session; tools share nothing but the issuer and the
  service. The reasons CS rejected tokens on a node (bearer, replayable,
  JWKS rotation, a clock) do not apply to a server that has all four.
- **Requests are fields, not bytes.** `POST /v1/sign` takes the kind
  (`payload-commit`, `control`, `binding`, `release`), the node id and the
  kind's fields (op, counter, version, digests), builds the message itself
  and returns `message ‖ signature ‖ leaf`. It never signs an opaque byte
  string, so the log says what was signed.
- **Policy.** Profiles in the ID4 mapping: `payload-signer` (commits,
  bindings), `operator` (control ops, listed per op), `release` (release
  key); each may name node-id patterns. Anything unlisted is refused before
  the HSM is called.
- **Audit log.** Append-only, hash-chained, shipped off the host. Per
  signature: time, the token's subject and client id (which tool), kind,
  node id, every field, the key, the leaf `(q_top, q_lower)` and
  SHA-256 of the signature. The leaf is unique per key, so it joins a
  node's report (LM5) to one log entry. The entry is written before the
  signature is returned; a failed write returns nothing (the leaf is spent,
  which is harmless).
- **Revocation** is the service refusing: removing a role stops the next
  signature. Nothing on a node expires, so there is no `time_floor`.
- **HSM.** PKCS#11 3.1 `CKM_HSS`, each tree a separate one-level key
  object; the service assembles the two-level HSS signature from the lower
  tree's signature and the top tree's stored signature over that tree's
  public key (RFC 8554 §6), the split across modules that SP 800-208
  allows for HSS. A software signer (LM11's rules: persist the next `q`
  before releasing, refuse a state older than the last signature) is the
  one listed exception, **lab only** (below).
- **Availability.** One active lower tree per key, so one active signer;
  high availability is a standby holding the next lower tree (higher
  `q_top`), and failover is one-way (LM12).

#### Keys, trees and their sizes

`LMS_SHA256_M24` (SHA-256/192), two-level HSS. Signature sizes, from RFC
8554's formulas (LMS public key 48 B, HSS adds 4 B):

| Top / lower | W8 / W8 | W8 top / W4 lower | W4 / W4 |
| --- | --- | --- | --- |
| H10 / H10 | 1 852 | 2 452 | 3 052 |
| H10 / H15 | 1 972 | 2 572 | 3 172 |
| H10 / H20 | 2 092 | 2 692 | 3 292 |

Verification per level is about `p·(2^w−1)/2` SHA-256 compressions on
average: 383 for W4 (`p` = 51), 3 315 for W8 (`p` = 26). W8 saves
1 200 bytes per signature and costs about 9× the hashing; LM1 measures both and picks.

Sizing, stated as assumptions to be corrected by the log: a fleet of
≤ 200 nodes, four signatures per deploy (commit, bind, stop, start), HIL
runs on the lab key (not here), at most 2 000 operations signatures a day.

- **operations: H10 top / H15 lower**, W from LM1. A lower tree is 32 768
  signatures, ≥ 16 days at that rate; the top tree certifies 1 024 lower
  trees, decades. H20 lower trees (1 048 576) would last years each but
  take about 2^20 × 6 630 ≈ 7·10^9 compressions to generate in the HSM
  (W8), unmeasured; H15 is 32× less.
- **release: H10 top / H10 lower.** About a million releases.
- The top trees are generated and kept offline (the root ceremony,
  `mw-pki`); the lower trees are generated in the online HSM, and a
  ceremony signs a stock of their public keys (default 8) in `q_top`
  order.

Exhaustion: a used-up lower tree is replaced by the next one in stock;
the HSS signature carries the new lower public key and its top signature,
so **a node needs nothing**. The service alerts at two left. A used-up top
tree (1 024 lower trees) is a new key and a re-claim of every node, with
presence; at the rate above, not in the life of the hardware.

#### Messages and frames

Every message starts with its tag and `alg u8`, the kind of the key that
signs it (2 = HSS/LMS, as in CN3's trailer; 3 reserved for XMSS^MT; 1 is
ECDSA P-384). The alg byte is covered by the signature and must equal the
pinned key's kind: a message cannot choose its algorithm. Digests are
SHA-256, the hash the verifier already has (LM1) and the one with hardware
on the RP2350 and the RT1050.

| Message | Layout | Bytes |
| --- | --- | --- |
| payload commit | `b"mw-payload-v3\0" ‖ alg ‖ node id 8 ‖ len u32 ‖ version u32 ‖ sha256(image)` | 63 |
| control | `b"mw-control-v3\0" ‖ alg ‖ node id 8 ‖ op u8 ‖ counter u64 ‖ subject 32` | 64 |
| binding | `b"mw-binding-v2\0" ‖ alg ‖ node id 8 ‖ sha256(image) ‖ version u32 ‖ sha256(record)` | 91 |

The control `subject` is the digest of what the op acts on (the payload
for start/stop, the trial image for `fw/*` and `os/*`), zero for op 9,
`Touch` (no action; it only raises the floors, LM12). The node id
replaces v1's 6-byte target. Counters stay host Unix milliseconds,
strictly increasing per node.

**The signature does not fit a frame.** 1 852 to 3 292 bytes against
`MAX_RAW_FRAME` = 1 024 (`serial::frame`, 5 bytes of frame overhead). It
is staged first, in chunks, at `sys/sig`:

| Field | Bytes | |
| --- | --- | --- |
| sig_id | 4 | u32 LE, chosen by the sender |
| offset | 2 | u16 LE, bytes already received |
| total | 2 | u16 LE, ≤ `SIG_MAX` = 4 096 |
| bytes | 1..768 | |

776 bytes of body and a 7-byte key leave ≥ 236 bytes of the frame for
link overhead; at most 6 chunks. The node keeps one staging buffer in RAM
(4 KiB): chunks must arrive in order; a new `sig_id` restarts it; it is
cleared by the next signed request whatever its result, after 30 s idle,
and by a reboot. Two senders staging at once make one of them retry
(`Denied`), never a wrong verification. `sys/sig` grants nothing, so it is
classified as open in wsgw (WG1) and needs no signature itself.

Request bodies then carry `sig_id u32` instead of a signature:

| Request | Body | Bytes |
| --- | --- | --- |
| `sys/loader/commit` | `version u32 ‖ sig_id` | 8 |
| control keys | `counter u64 ‖ subject 32 ‖ sig_id` | 44 |
| `sys/payload/bind` | record ‖ `version u32 ‖ sig_id` | record + 8 |
| `sys/trust/claim` | `kind u8 ‖ HSS public key` (`L u32 ‖ 48`) | 53 |

A bind trailer shrinks from 68 to 8 bytes, so every record that fits a
frame today still does. Firmware and Linux roots need no staging: the
signature is in the image's trailer (CN3), which streams with the image.

#### Rules on the node

The trust record adds the key kind, the HSS public key (52 B), `top_floor`
(the highest `q_top` accepted) and `last_leaf` (`q_top << 32 | q_lower`).
A signed request is accepted only if:

1. a complete staged signature with the body's `sig_id` exists;
2. it parses as HSS with `L` = 2, the top tree's type codes equal the
   pinned key's, and the lower tree's are in LM1's set;
3. `HbsVerifier` verifies it over the message the node rebuilds from its
   own node id and the body, with the pinned key;
4. `q_top ≥ top_floor`;
5. the replay rules: `version > min_version` (commit, binding), `counter`
   above the last accepted (control).

Then `top_floor = q_top`, `last_leaf` and the counters are persisted
before the request takes effect. Any failure is `Denied`. An HSS-claimed
node refuses every v1 body: no downgrade. A node claimed with a v1 key
keeps the v1 rules (ID's exception). Over serial, the keys keep their
empty bodies (physical access is the authority there, as today).

`top_floor` is the revocation a node can do without a clock: once a node
has accepted a signature from lower tree `k + 1`, tree `k` is refused
there. Node leaf reuse is not checked; that is the service's invariant.

#### The verifier seam, and XMSS

One interface, in `loader::trust` (no_std):

    trait HbsVerifier {
        fn verify(&self, key: &PinnedKey, msg: &[u8], sig: &[u8])
            -> Result<Leaf, Refused>;
    }

`PinnedKey`'s kind picks the implementation (2 = HSS/LMS, LM1;
3 = XMSS^MT); the `alg` byte in every message and trailer must equal it.
`Leaf` is `(q_top, q_lower)` for both. Swapping to XMSS is a new kind
byte, a second implementation and a re-claim: no message, trailer,
staging or service API changes.

XMSS/XMSS^MT (RFC 8391, also SP 800-208) replaces LMS **only if**:

- the HSM chosen for `mw-signer` or the ceremony has SP 800-208 XMSS but
  not HSS/LMS (the model is not chosen yet: LM7);
- a reviewer or accreditor requires XMSS's tighter security proof
  (standard-model, multi-target bounds via bitmasks) over LMS's;
- a customer or CNSA profile names XMSS alone.

It would not help with anything else: it is as stateful (the same
service), slower to verify (WOTS+ with bitmasks costs about three hash
calls per chain step, plus an L-tree per signature) and adds the L-tree
and bitmask code to every MCU verifier. Its SHA-256/192 sets fit
`SIG_MAX`: XMSS^MT-SHA2_20/2_192 signs in 2 955 bytes; an n = 32 set
(4 963 B) would need `SIG_MAX` = 5 120. **No such need found
(2026-12-09).**

#### Bench and tests

- **Bench and HIL:** a lab `mw-signer` on the bench host, with its own lab
  keys, on the software signer (the lab-only exception). Bench boards are
  claimed with the lab operations key and run firmware built with the lab
  release key. A board moves between lab and production only by re-claim
  with presence (and a release-key change is a reflash over the physical
  path, CN's table).
- **Unit and host tests:** an in-process software signer with throwaway
  H5/H10 keys; no service.
- Offline bench work therefore needs the bench host, not the network.

#### What stays ECDSA P-384 (CNSA 1.0)

LMS cannot sign a handshake: a TLS CertificateVerify is one signature per
connection, made by the endpoint itself, which would put leaf state in
every node and every tool. So these stay ECDSA P-384 / SHA-384, with
ML-DSA-87 as their CNSA 2.0 change point (`mw-key`'s suite):

- mesh TLS identities and handshakes: zenoh, `mtls_lite`, wsgw ingress
  (CN13–CN18, CN21; keys in hardware per ZK…, "Mesh TLS keys held in
  hardware");
- the enrolment of those identities and the issuing CAs (ID…, ID6);
- `mw-signer`'s own TLS certificate, and sshd (CN19).

#### CNSA framing

LMS and XMSS are CNSA 2.0 algorithms for **software and firmware
signing**. Firmware, Linux roots, releases and payload images are inside
that scope. Bindings (configuration of software) are at its edge; control
requests are outside it: CNSA 2.0's general-purpose signature is
ML-DSA-87. SP 800-208 itself names firmware as the intended use but states
its conditions as key generation and signing in a hardware module that
does not export the private key, with state managed there, not as a list
of message kinds; this design meets those conditions in production. It is
still beyond CNSA 2.0's stated use, and **marked for review**. Reasons
kept: one verifier on every node instead of two (the P-384 verifier is
113 KiB of `.text`, CN2); ML-DSA-87 (4 627-byte signatures, 2 592-byte
keys) has no TPM, token or WebCrypto support to give operators keys
either; and a central signer gives attribution and immediate revocation
that per-operator keys did not. The lab software signer is outside SP
800-208 and is never used for production keys.

#### CS, mapped (if un-deferred)

| CS | Under LM |
| --- | --- |
| CS1 `mw-cert-v1` | dropped: no operator certificates |
| CS2 node rules | replaced: LM4 (same refusal tests, HSS instead of a chain) |
| CS3 streaming SHA-384 | replaced: SHA-256 digests in LM2 (the LMS hash) |
| CS4 record with CA and `time_floor` | replaced: LM5 (key kind, `top_floor`, `last_leaf`) |
| CS5 issuer issues `mw-cert-v1` | replaced: LM7 (`mw-signer`, ID4 profiles) |
| CS6 `claim --ca`, `MW_SIGNER` | replaced: LM9 (`claim --hss`, `MW_SIGNER_URL`) |
| CS7 `sys/trust/time` | dropped: nothing expires; LM12 retires trees |
| CS8 page signs with WebCrypto P-384 | replaced: LM10 (page asks `mw-signer`) |
| CS9 `sys/trust/info` subject, serial | replaced: LM5 (fingerprint, `top_floor`, `last_leaf`) |
| CS10 P-384 verify time | replaced: LM1's measurement |
| CS11 evidence names cert subject | replaced: LM13 (audit log joined on `last_leaf`) |
| 24 h certificates, `time_floor` | dropped with CS1/CS7 |
| OAuth-on-node, RSA, P-256 rejections | kept |

#### Rejected, and why

- **LMS keys held by operators.** No TPM, smart card or WebCrypto holds
  LMS state; a software key per operator reuses leaves on every backup
  restore and is a file to copy.
- **CS for payloads and control, LMS for firmware only** (CN's first
  draft). Two verifiers on every node, certificates, `time_floor` and
  `sys/trust/time`; the deferred decision is all-LMS, and today's design
  is all-P-384 (CS…, CN…).
- **ML-DSA-87 now.** Larger than LMS on the wire, no hardware or browser
  key stores yet, and a second verifier beside LM1.
- **One key for release and operations.** The online HSM would then be
  able to sign firmware.
- **The signature inside the payload image stream** (a trailer, like
  CN3). Control and bind requests have no stream; one staging mechanism
  serves all three, and a per-node payload signature would make the image
  bytes per-node.
- **The service signs opaque bytes.** The log could not say what was
  signed, and a tool could get any message signed under a permitted kind.

#### Costs and open risks

- **Availability.** Deploying, starting, stopping, binding and activating
  firmware over a network all need the signing service. Stopping a payload
  remotely during an outage is not possible; serial (physical) still
  works. Open decision: whether a per-node, single-use pre-signed stop is
  wanted.
- Leaves: every request spends one; a runaway tool spends a lower tree in
  hours. The service rate-limits per subject.
- 4 KiB of RAM for staging on every MCU, and LMS verify time per request
  (LM1) instead of at boot only.
- The HSM model is open, and so is whether it supports `LMS_SHA256_M24`;
  with only `M32` (SHA-256/256) an H10/H15 W8 signature is 3 124 bytes,
  inside `SIG_MAX`.
- SHA-256 image digests where CNSA 2.0 lists SHA-384/512 for general
  hashing: chosen to keep one hash in the verifier; for review.
- The verifier is our code (LM1), not validated; say "CNSA algorithms".

#### Requirements, deferred (backlog, in implementation order)

Backlog: none of these is open work until this section is un-deferred.

- [ ] LM1 LMS verify-only module (no_std, no allocation, no unsafe):
  HSS with one or two levels of `LMS_SHA256_M24_H10`/`_H15` and LM-OTS
  `SHA256_N24_W4`/`_W8`, every other type code refused, behind
  `HbsVerifier` and `PinnedKey` in `loader::trust` as kind 2; kind 3
  refused until implemented. Tested against RFC 8554 Appendix F (the
  SHA-256/256 path of the same code) and NIST SP 800-208 SHA-256/192
  vectors, with refusals for a flipped bit in each field, a wrong type
  code, `q` out of range, a truncated signature and an `alg` byte other
  than the pinned kind; `Leaf` returned for an RFC 8554 vector. Spike
  first: its code size and verify time on the RP2350 and the nRF52833
  (bootloader build, SHA-256 in hardware on the RP2350), for H10 and H15
  with W4 and W8; the chosen parameter set is written here.
- [ ] LM2 Codecs for `mw-payload-v3`, `mw-control-v3` (op 9 `Touch`
  added) and `mw-binding-v2`, with streaming SHA-256 of the image in the
  loader; one golden vector each shared by the node, `mwctl`, `mw-signer`
  and the page.
- [ ] LM3 `sys/sig` staging: codec and state machine with `SIG_MAX`,
  768-byte chunks, in-order offsets, `sig_id` restart, 30 s idle and
  clear-after-use; each refusal tested, and a test that the largest chunk
  with its key fits `MAX_RAW_FRAME` with the link overhead.
- [ ] LM4 Node rules (`claim_hss`, `accept_commit_hss`,
  `accept_control_hss`, `accept_binding_hss`), each refusal tested: a v1
  body on an HSS node, another node id, a swapped op or subject, a lower
  counter or version, `q_top` under `top_floor`, a staged signature for
  another `sig_id`, a truncated one.
- [ ] LM5 The trust record carries the kind, the HSS key, `top_floor` and
  `last_leaf`, persisted before acting, on every firmware;
  `sys/trust/info` reports the key's fingerprint, `top_floor` and
  `last_leaf`.
- [ ] LM6 Per firmware (ESP family, RP, nRF52, RT1050, posix-node; STM32
  with CN9): `sys/sig` and the v3 handlers wired, staging in RAM, the
  request's verify time from LM1 within the board's budget or listed here
  as an exception.
- [ ] LM7 `mw-signer`: the API from fields, token validation (issuer,
  audience), the ID4 profiles with every unlisted combination refused, the
  hash-chained audit log written before release, a per-subject rate
  limit, and two backends (PKCS#11 3.1 `CKM_HSS`, the software signer for
  the lab). Tested: a crash between persist and release never reuses a
  leaf; a failed log write returns no signature. The HSM model is chosen
  here and its `LMS_SHA256_M24` support recorded.
- [ ] LM8 Tree lifecycle: `mw-pki` generates the offline top trees and
  signs a stock of lower-tree public keys; `mw-signer` switches to the
  next in `q_top` order on exhaustion and alerts at two left. Tested with
  H5 trees in the software backend.
- [ ] LM9 `mwctl trust claim --hss <KEY>`; `MW_SIGNER_URL` named once
  (flag > env > config), `mwctl signer` prints it, its source and the
  pinned-key fingerprints; `mwctl` asks the service, stages, then sends
  the request. aluda calls `mwctl` with no flag.
- [ ] LM10 The page asks `mw-signer` with its own OAuth session and sends
  `sys/sig` and the request through wsgw; WG1 classifies `sys/sig` open.
  wsgw still never signs.
- [ ] LM11 Release key on LMS: `mwctl fw sign --lms` (and `mw-pki` for
  the top tree), HSS with an offline top tree; the bottom tree in an HSM
  through PKCS#11 3.1 `CKM_HSS` (`mw-signer`'s `release` profile or the
  offline release ceremony), or a software signer that persists and syncs
  the next `q` before releasing a signature and refuses to start on a
  state older than its last signature. Tested: a crash between persist
  and release never reuses a leaf. CN3 trailers then carry `alg` 2,
  `mw-boot`'s compiled-in key is the release HSS key, and `mw-release-v2`
  replaces `mw-release-v1` for UP and OS1 on an HSS node.
- [ ] LM12 Retiring a lower tree: after a switch, the fleet tool sends
  `Touch` to every reachable node. Tested: a node that accepted tree
  `k + 1` refuses tree `k`.
- [ ] LM13 aluda's evidence record names the signer from the audit-log
  entry for the node-reported `last_leaf`; a missing or mismatched entry
  fails the record.
- [ ] LM14 Bench: `just signer-lab` runs the lab service on the bench
  host; `just provision` claims bench boards with the lab key and HIL uses
  it; `mwctl trust claim` refuses a lab key without `--lab`.

### Mesh TLS keys held in hardware (ZK…)

Backlog. Every signing key and CA can already be held where it cannot be
read back (a PKCS#11 token, a TPM through `tpm2-pkcs11`, WebCrypto with
`extractable: false`). The mesh TLS identities cannot. `ClientTls` is
three PEM paths; zenoh 1.10 (`zenoh-link-tls` 1.10.1) reads them from the
endpoint configuration and builds its own rustls config, with no hook for
a key held elsewhere. So an operator's `tool-*` identity, a node's mesh
identity (even when `mw-posix-node` keeps its board key in the TPM through
`Chip::Pkcs11`), `mw-wsgw` and the router all hold a key file
(`docs/wsgw.md` §3, `aluda/docs/fleet-rung.md` §6).

rustls 0.23 needs no key bytes: a `ResolvesClientCert` /
`ResolvesServerCert` returns a `CertifiedKey` whose `SigningKey` can sign
through PKCS#11. The gap is that zenoh does not let a caller supply one.

Options, in order of preference:

- **A rustls resolver in zenoh's TLS link.** Patch `zenoh-link-tls` so a
  session or router can be given a client and server certificate resolver
  instead of key paths, and offer it upstream. Every zenoh process gets a
  hardware key, and the router keeps seeing the client certificate it
  applies access rules to. Until it lands upstream, a pinned fork in
  `[patch.crates-io]`, tracked against each zenoh upgrade.
- **A local TLS sidecar** holding the key through PKCS#11 (ghostunnel or
  similar), zenoh speaking plain TCP to it on loopback. Works for clients
  only: on the router it would hide the client certificate from zenoh's
  access control, so the router keeps in-process TLS. A stopgap, not the
  design.

Rejected: keeping the key file and encrypting it at rest. The process
still holds the plaintext key in memory and the unlock secret beside it;
it moves the problem, it does not remove it.

The key is ECDSA P-384 for CNSA 1.0 once the mesh CA is reissued (ID6);
the store must have P-384 (see CS, "On the host").

- [ ] ZK1 Spike: a zenoh 1.10 client session whose TLS client key signs
  through a PKCS#11 token (SoftHSM in the test), connecting to a router
  that checks it; measure the handshake against a file key.
- [ ] ZK2 `zenoh-link-tls` accepts a client and a server certificate
  resolver; proposed upstream, carried as a pinned fork until merged.
- [ ] ZK3 `ClientTls` gains a key source: a PEM file (tests only) or
  `pkcs11:<LABEL>`, the same syntax as `MW_SIGNER`.
- [ ] ZK4 `mw-posix-node` uses its `Chip::Pkcs11` board key for its mesh
  identity: one key per board, in the TPM, for both the CSR and TLS.
- [ ] ZK5 `mwctl --zenoh` and aluda's fleet form take the operator's mesh
  identity from a token; `enroll` stops writing a key file for it.
- [ ] ZK6 `mw-wsgw` and the router hold their keys in a TPM or HSM.
- [ ] ZK7 A check fails the build if a production image or NixOS module
  configures a mesh key file (tests and the demo VM, which has no TPM,
  are exempt and listed).

### No fuse or OTP writes (NF…)

Nothing in this repository burns a microcontroller's one-time-programmable
memory: no ESP32 eFuse (secure boot, flash encryption, JTAG disable, keys),
no RP2350 OTP row (secure boot, boot flags, rollback counters, keys), no
i.MX RT fuse word (boot configuration, `BT_FUSE_SEL`, `SEC_CONFIG`, keys).
A burned fuse can never be cleared and can brick a board, and the design
never needs one: trust is the claimed key in flash (`loader::trust`), boot
safety is A/B with try-before-you-buy, and the firmwares only *read* their
identities (the ESP base MAC, the RP2350 chip id, the RT1050 unique id from
OCOTP's shadow registers).

- [x] NF1 No fuse or OTP writer is called, named or scripted anywhere
  (firmware, tools, scripts, build files): esp-idf `esp_efuse_*` writers,
  `espefuse`/`espsecure`, secure-boot and flash-encryption switches;
  embassy-rp `otp::write_raw_word`/`write_ecc_word`, the boot ROM's
  `otp_access` and `explicit_buy`, `picotool otp|seal|encrypt`; OCOTP
  register writes (PAC `.write`/`.modify`, or its address `0x401F_4xxx`),
  `blhost`/`sdphost`/`elftosb`. Reads stay allowed —
  `scripts/check-no-fuse-writes.sh`, CI job "No fuse or OTP writes"
  (checked against planted violations).
- [x] NF2 The ROM's OTP writer is `unsafe` and every firmware crate root
  forbids `unsafe` (the two local exceptions are the RT1050 bootloader's
  jump and an ESP ADC peripheral steal); embassy-rp's *safe* OTP writers
  are also `clippy::disallowed_methods` in `firmware-rp/clippy.toml`.
- [x] NF3 The i.MX RT debug tools refuse, before the probe sees it, any
  memory write that touches the OCOTP controller (`0x401F_4000`–`0x401F_8000`):
  every J-Link command list (`jflash.jlink`, also refusing OTP/eFuse
  commands and writes it cannot bound), every GDB `M`/`X` packet
  (`rsp.Rsp.cmd`) and every `probe-rs write` (`ramload.probe_rs`, `flash.py`)
  — `firmware-imxrt/tools/fusesafe.py` (self-test run by the CI check,
  which also requires each tool to import it).
- [x] NF4 Firmware updates never make the RP2350 bootrom write OTP: an
  image with an OTP rollback version (the only image field the bootrom
  burns, and only in secure boot) is refused by the device at commit and
  by `mwctl`/`mw-release` before sending or publishing —
  `fw_ota::machine::acceptable`,
  `fw_ota::machine::tests::y3_verification_failures_abandon_the_transfer`,
  `mwctl::fw::load_image` (`ImageError::Rollback`). The explicit buy is a
  flash rewrite of the image's first sector, never the ROM call.

- [x] NF5 STM32: nothing writes the option bytes (RDP level 2 is
  permanent; `nBOOT` bits can lock out the ROM bootloader) or the OTP area.
  The check names FLASH `OPTR` writes through the PAC, `set_rdp`,
  `set_obl_launch` and `set_optstrt`, the OTP and option byte addresses,
  STM32CubeProgrammer, `st-flash --area=option` and `dfu-util` on an
  alternate setting other than 0; `just provision stm32` refuses an image
  with a section in 0x1FFF_0000–0x1FFF_FFFF, and `just
  provision-stm32-dfu` writes alternate setting 0 (internal flash) only —
  `scripts/check-no-fuse-writes.sh` (checked against planted violations).

What this cannot cover: a release's own code. A firmware image signed by
the root runs with full access to its chip, so the guarantee for released
firmware is that it is built from this repository, where NF1–NF2 hold.

### Over-the-air payload update (O…)

A claimed ESP base firmware device (ESP32, ESP32-S3: feature `espnow`)
accepts signed payload updates over ESP-NOW. The host reaches it through a
USB↔ESP-NOW bridge (`tools/espnow-bridge/esp8266`, an ESP8266 running a
dumb-radio Arduino sketch) with `mwctl --port <bridge> --espnow <MAC>`.
Every decision is Rust: the request/response rules in `middleware::rpc`
(always built, `no_std`, no heap), the over-the-air policy in
`esp_base::ota`, and the host client in `mwctl::air`.

**Request/response frames.** A request or response is one ESP-NOW frame,
magic `MR` (not the publications' `MW`, so publication receivers skip it as
foreign), version 1: `MR | 1 | kind (1 request, 2 response) | id u16 LE |
to MAC 6 | key length u8 + key + body` (requests) or `| status u8 + body`
(responses; status 0 or a `HandlerError` code). Key and body share 237
bytes, so a `sys/loader/chunk` over the air carries 217 image bytes. The
requester resends on timeout with the **same** id; the responder replays a
cached response to a repeat instead of running the handler again, so a
resent `commit` or `start` never acts twice. Responses go unicast to the
requester.

**Reply cache bound to request content** (from 2026-10-31, after a
security review found cross-request poisoning: the cache was keyed by
`(peer MAC, id)` alone, so a station spoofing a victim's MAC could send
the victim's next id first, have its own request run and cached, and the
victim's genuine request with that id, a signed `start` or `stop`
included, would be taken for a repeat, never run, and answered with the
spoofed result). Every cache entry and the request in flight also carry a
`rpc::RequestDigest`: SHA-256 over a domain tag, the key length, the key
and the body, truncated to 128 bits (local state, not on the wire). Only
a byte-identical request replays; the same `(peer, id)` with another
digest is a different request, admitted as a new one (executed when
nothing is in flight, busy otherwise) with its own cache entry, so a
legitimate retransmission stays idempotent and a spoofed request can
neither suppress nor answer for a genuine one. The other entry is kept
until least recently used, so alternating requests do not re-run each
other. A CRC-32 was rejected: an attacker can match any CRC. SHA-256 is
`sha2`'s block function behind `loader::sha256`, which is therefore built
in every configuration (no_std, no heap). This does not authenticate the
MAC: a spoofer can still send its own requests in the victim's name, a
spoofed request in flight delays the genuine one by a resend, and signed
control requests remain the authority for start, stop and commit.

**Policy** (`esp_base::ota::admit`, before dispatch, over the air only;
from 2026-10-30, after a security review found that anyone in radio range
could stop, restart or abort the running payload — ESP-NOW is
unauthenticated and its source MAC spoofable — and that a non-owner's
unsigned commit aborted the owner's transfer):

| request over the air        | unclaimed | claimed |
|-----------------------------|-----------|---------|
| `sys/info`, `sys/trust/info` | `Denied` | allowed (read only) |
| `sys/loader/begin`          | `Denied`  | allowed: *stages* into the inactive slot; the active image and the running payload are untouched; takes the transfer over |
| `sys/loader/chunk`          | `Denied`  | the transfer's owner only (else `InvalidRequest`) |
| `sys/loader/commit`         | `Denied`  | owner checked first (a non-owner gets `InvalidRequest`, loader untouched); then signed only, `TrustState::accept_commit` (pinned key, version above the last); the owner's unsigned commit is `Denied` and ends its transfer; an accepted commit activates the staged image and stops the old payload |
| `sys/payload/start`, `stop` | `Denied`  | signed control request only (below), else `Denied` |
| `sys/trust/claim`, anything else | `Denied` | `Denied` |

**Publications and requests** (with middleware 0.5, E18): two frame
formats cross the radio and they never mix. Publications (`MW`) are
`app/...` from a payload and `disc/...` from the radio task's own beacon
only, received on `app/...` and `disc/...` only; `sys/...` is never a
publication over the radio. Requests (`MR`) are the only way `sys/...`
crosses it, they are built only by the radio task (responses) or the host
(requests), and the table above admits them. A payload cannot send an
`MR` frame: whatever it publishes is wrapped in an `MW` sample.

Serial is unchanged (physical access is the authority there): a serial
`begin` stops the payload and shows `Loading`, `start`/`stop` take empty
bodies, unsigned commits follow the trust rules. `sys/info` stays refused
over the air on an unclaimed device: an unclaimed device has no key to
check anything against and does not advertise itself to the air.

**Staging.** The running payload never reads flash after its start (the
image buffer is only needed to compile it) and a transfer only writes the
inactive slot, so a `begin` over the air (`Context::staging`) erases and
fills the inactive slot while the payload keeps running; the status stays
what it was during the transfer and when it fails. Only a commit that the
trust rules accept writes the slot header, which activates the new image,
and stops the old payload (`Action::Activate` stops it; status
`Stopped`). A storage failure stops the payload only after a serial
`begin` (`dispatch::after_storage_failure`). The worst a radio attacker
without the key can do is a denial of service of the *update*: take the
transfer over with a `begin`, or spoof the owner's MAC and send chunks
that spoil the staged image, whose commit then fails its CRC or signature
check. It can never stop, start, replace or roll back the running
payload.

**Signed control requests** (`middleware::loader::trust`): over the air
`sys/payload/start` and `stop` carry `[counter u64 LE][signature 64]` (72
bytes), an Ed25519 signature by the pinned key over the 29-byte message
`b"mw-control-v1\0" || op u8 (1 start, 2 stop) || target MAC 6 ||
counter u64 LE`, the target being the device's own station MAC.
`TrustState::accept_control` accepts it only when the signature verifies
(`verify_strict`) and the counter is strictly above the last accepted one;
the controller saves the new counter with the trust record *before*
acting (failure: `Internal`, nothing done) and then dispatches the key
with an empty body. A captured request can therefore not be replayed
(counter used), sent to another device (MAC signed), turned into the
other command (op signed) or used as a payload signature (different
tag). A claim of a new key resets the counter to 0. `mwctl` uses the Unix
time in milliseconds as the counter (`--counter` overrides), so no read
is needed and `sys/trust/info` is unchanged; a host whose clock lags the
last accepted counter is refused with an explanation. `stop` stays
available over the air (signed), because stopping a payload remotely is
the point of the feature and the signature makes it as safe as `start`;
`upload --start` over the air sends the commit and then a signed start.

**One loader.** Serial and radio share the dispatcher's loader. The
requester whose `begin` started the transfer owns it; a `begin` from anyone
takes it over, and a `chunk` or `commit` from a non-owner is
`InvalidRequest` without touching the loader — checked before the
signature rule, so a non-owner's unsigned commit cannot end the owner's
transfer. Both serial ports count as one requester; radio requesters are
told apart by MAC.

**Bridge framing** (`mwctl::bridge`, 460800 baud): COBS + CRC-16 frames,
`Send {dst, data}` host → bridge, `Recv {src, data}`, `Hello {mac,
channel, version}`, `Stats` (six counters) and `Sent {ok, dst}` (the
driver's send callback: MAC-level acknowledgement) bridge → host, `Query`
host → bridge.

- [x] O1 Request and response frames have the layout above, round trip,
  fill exactly one 250-byte frame at the limits (64-byte key with 173 body
  bytes; 217-byte chunk; 237-byte response body), refuse larger messages
  before sending, and reject malformed frames —
  `rpc::tests::o1_frames_round_trip_and_layout`,
  `o1_largest_messages_fill_one_frame_and_larger_ones_are_refused`,
  `o1_malformed_frames_are_rejected`.
- [x] O2 A requester accepts only the response with its call's id, from the
  peer it asked, addressed to itself, and its attempts are bounded —
  `rpc::tests::o2_a_call_accepts_only_its_own_response_and_bounds_attempts`.
- [x] O3 A responder runs each request once: repeats are replayed from a
  bounded least-recently-used cache, repeats (and other requests) while one
  runs are dropped, an abandoned or 10 s old request frees it, and bodies
  over the cache size are not cached —
  `rpc::tests::o3_a_request_runs_once_and_repeats_replay_its_response`,
  `o3_the_cache_is_bounded_least_recently_used_and_skips_large_bodies`,
  `o3_an_abandoned_or_stale_request_frees_the_responder`.
- [x] O4 `espnow::rpc::RpcRequester` (`Requester`) and `RpcResponder`
  (`Responder`) work end to end over an in-memory air that loses,
  duplicates and reorders frames: a lost request is resent with the same
  id, a lost response is replayed without running the handler again, a
  duplicated or delayed request runs once, a delayed response never
  answers a later call, attempts are bounded, and frames for or from other
  stations are ignored —
  `espnow::rpc::tests::o4_request_and_response_end_to_end`,
  `o4_a_lost_request_is_resent_with_the_same_id`,
  `o4_a_lost_response_is_replayed_without_running_the_handler_again`,
  `o4_a_duplicated_request_runs_once`, `o4_reordered_frames_never_mix_answers`,
  `o4_attempts_are_bounded_and_other_stations_are_ignored`,
  `o4_oversized_requests_and_small_buffers_are_errors`. On the 0.5
  contract `RpcRequester::request_with` bounds a call with
  `options.timeout` (`Retry::within`: shorter and fewer attempts, at least
  one; `None` keeps `attempts` × `timeout_ms`), refuses a `Target::Node`
  other than its peer (`WrongTarget`) before sending, and the responder's
  handler sees the requester's MAC as `RequestMeta::sender` —
  `o4_request_options_bound_the_call_and_target_only_the_peer`; `espnow` builds for
  `thumbv6m-none-eabi` (`scripts/check-features.sh`).
- [x] O5 The bridge framing round trips, rejects bad CRC, COBS, types and
  lengths, and is found behind the ESP8266's delimiter-less boot banner;
  the C++ codec of the sketch reproduces the Rust golden frames byte for
  byte (also checked by an independent Python COBS/CRC script) —
  mwctl `bridge::tests::o5_messages_round_trip_through_the_wire`,
  `o5_golden_frames_match_the_bridge_firmware`, `o5_bad_frames_are_rejected`,
  `o5_frames_split_out_of_a_noisy_stream`, `o5_macs_parse_and_format`;
  `tools/espnow-bridge/check.sh` (`test_bridge_frame.cpp`, then the sketch
  compiles for `esp8266:esp8266:generic`).
- [x] O6 Over the air an unclaimed device refuses everything; a claimed one
  allows only the update keys, never `sys/trust/claim`, and only signed
  commits, while serial keeps its rules —
  `ota::tests::o6_an_unclaimed_device_refuses_the_air_entirely`,
  `o6_a_claimed_device_allows_only_the_update_keys_over_the_air` (also
  `app/...` and `disc/...` keys: they are publications, never requests),
  `o6_a_commit_over_the_air_must_be_signed`.
- [x] O7 The begin's requester owns the transfer; a begin from the other
  side takes it over and the abandoned side's chunks and commit are
  refused without disturbing it; the owner's unsigned commit over the air
  ends the transfer; a signed replay is `Denied` with the image kept
  (through the real dispatcher) —
  `ota::tests::o7_only_the_owner_continues_a_transfer`,
  `o7_begin_takes_the_transfer_and_its_end_frees_it`,
  `ota::tests::session::o7_a_serial_begin_aborts_an_air_transfer`,
  `o7_an_air_begin_aborts_a_serial_transfer_and_completes_signed`.
- [x] O8 The radio task keeps at most four requesters registered as
  unicast peers (least recently used replaced), and its request counters
  saturate and are logged on change at most every 5 s —
  `radio::tests::o8_unicast_peers_are_bounded_and_rpc_counters_saturate`.
  The shell (`src/shell/radio.rs`) taps `MR` frames off the radio before
  the transport, hands new requests to the controller as `Port::Radio`
  requests tagged with the sender's MAC, and answers repeats from the
  cache.
- [x] O9 `mwctl --espnow <MAC>` runs `info`, `trust info|claim`, `upload`
  (217-byte chunks, signed commit) and `start`/`stop` through the bridge
  with the same `Device` code as serial; it learns the bridge's MAC from
  `Hello`, retransmits with the same id (300 ms per attempt, 5 s for
  begin/commit/start, 10 attempts, a 30 ms wait after an unacknowledged
  send), and never runs a step twice on a lossy link; `monitor` and
  `reset` are refused with `--espnow` —
  mwctl `air::tests::o9_info_over_the_air_learns_the_bridge_first`,
  `o9_upload_over_the_air_survives_loss_and_never_runs_a_step_twice`,
  `o9_refusals_are_device_errors_and_attempts_are_bounded`;
  `plan::tests::o9_air_plans_use_chunks_that_fit_one_espnow_frame`;
  `cli::tests::o9_espnow_selects_the_bridge_and_refuses_local_commands`.
- [x] O10 On hardware (2026-10-30; ESP32-S3 `e4:b0:63:81:d3:24` on
  `/dev/ttyACM0`, bridge ESP8266EX `5c:cf:7f:72:f6:54` on `/dev/ttyUSB0`):
  after `trust claim` over serial, `info` and `trust info` over the air
  answered; a signed `upload echo.wasm --start` (version 1000) installed
  and started, and the S3's own serial showed `ota: sys/loader/begin from
  5c:cf:7f:72:f6:54`, `trust: signed payload accepted, min_version 1000`,
  `echo: started`, status running; `mwctl --port /dev/ttyACM0 info` said
  running.
- [x] O11 On the same hardware, over the air: with the device unclaimed,
  `info`, `trust info`, `upload` and `stop` were `Denied` (`ota: ...
  refused: device unclaimed`); claimed, an unsigned upload was `Denied` at
  commit (`commit over the air must be signed`, transfer ended, status
  stopped), a stale (1000) and an older (999) signed version were `Denied`
  (`needs a valid signature and version > 1000`), and `trust claim` was
  `Denied` (`not allowed over the air`).
- [x] O12 On the same hardware: a serial upload begun 0.6 s into an
  over-the-air upload took over (the air side failed at step 35/109 with
  `InvalidRequest`, the device logged `chunk from 5c:cf:... refused:
  another requester owns the transfer`) and installed; an over-the-air
  upload begun 0.25 s into a serial upload took over the same way (serial
  failed at step 23/48) and installed and started.
- [x] O13 Throughput on the same hardware: `bench.wasm` (23072 bytes, 109
  requests) installed signed in 1.62 s, 1.62 s and 1.69 s (about 14 KB/s),
  `echo.wasm` (2686 bytes) with start in 0.32 s; no retransmission and no
  unacknowledged send in any hardware run (the retransmission path is
  covered by O4 and O9 on the host).
- [x] O14 A transfer begun over the air stages into the inactive slot:
  `begin` is `Erase { stop: false }`, the status (`Running` included) is
  unchanged by begin, chunks, failures, a spoiled image or a refused
  commit, and only an accepted commit activates the image and stops the
  old payload; the active image stays loadable throughout; a storage
  failure stops the payload only after a serial `begin`; a serial `begin`
  still stops it and shows `Loading` —
  firmware `dispatch::tests::o14_a_staged_transfer_leaves_the_running_payload_alone_until_commit`,
  `o14_a_failed_or_spoiled_staged_transfer_keeps_the_payload_running`,
  `o14_storage_failures_stop_the_payload_only_after_a_serial_begin`;
  `store::tests::o14_staging_keeps_the_active_image_loadable_and_a_spoiled_one_never_activates`;
  `ota::tests::session::o14_an_air_transfer_never_disturbs_the_running_payload_before_a_signed_commit`.
- [x] O15 Ownership is checked before the signature rule: a non-owner's
  unsigned commit is `InvalidRequest` (`NotOwner`) and leaves the owner's
  transfer to complete; only the owner's unsigned commit ends it —
  `ota::tests::o15_ownership_is_checked_before_the_signature_rule`,
  `ota::tests::session::o15_a_non_owners_unsigned_commit_leaves_the_owners_transfer_to_complete`.
- [x] O16 Over the air `start`/`stop` need a signed control request: empty
  or malformed bodies are `Denied` (`UnsignedControl`), a signature by
  another key, for another device or the other command, or with a counter
  not above the last is `Denied` (`ControlRefused`); an accepted one acts
  once and its replay is `Denied`; serial needs no signature —
  `ota::tests::o16_start_and_stop_over_the_air_need_a_signed_body`,
  `o16_a_signed_control_names_this_device_this_command_and_a_new_counter`,
  `ota::tests::session::o16_signed_start_and_stop_act_once_and_replays_are_denied`;
  middleware `loader::trust::tests::control_message_and_bodies_have_the_documented_layout`,
  `crypto::control_golden_vector_verifies`,
  `crypto::control_requests_need_the_pinned_key_this_device_this_op_and_a_new_counter`;
  firmware `dispatch::tests::trust::reclaim_needs_the_rekey_window` (a
  claim resets the counter, a commit keeps it).
- [x] O17 The last accepted control counter is persisted with the trust
  record (format 2, migrated from format 1, see T8) before the request
  acts, and is never lowered for the same key —
  `trust_store::tests::saves_never_lower_the_control_counter_for_the_same_key`,
  `format_1_records_load_with_counter_zero_and_migrate_on_the_next_save`,
  `power_loss_at_any_operation_keeps_old_or_new_record`.
- [x] O18 `mwctl --espnow` signs `start`, `stop` and `upload --start` with
  `--key` for the target MAC (counter `--counter` or Unix milliseconds),
  refuses `upload`/`start`/`stop` over the air without `--key` and
  `start`/`stop --key` over serial with a usage error, and explains a
  `Denied` start/stop; the control signature reproduces the middleware
  golden vector —
  mwctl `sign::tests::golden_control_vector_is_reproduced`,
  `default_counter_is_unix_milliseconds`;
  `cli::tests::o9_espnow_selects_the_bridge_and_refuses_local_commands`,
  `rejects_bad_trust_and_key_usage`; `air::tests::o9_upload_over_the_air_survives_loss_and_never_runs_a_step_twice`,
  `o9_refusals_are_device_errors_and_attempts_are_bounded`;
  `error::tests` (`sys/payload/stop` explanation).
- [x] O19 On hardware (2026-10-30, same boards; firmware flashed over the
  format-1 trust record claimed at `min_version` 3000 with `echo`
  running, which loaded as claimed/3000/counter 0): over the air, unsigned
  `stop` and `start`, a 72-byte zero "signature", and `trust claim` were
  `Denied` (`refused: start/stop over the air must be signed by the pinned
  key`, `control signature invalid ...`, `not allowed over the air`);
  `begin` and 20 chunks of `bench.wasm` without a commit left `echo`
  running (`ota: staging into the inactive slot; the payload keeps
  running`); a signed `stop` stopped it, the identical replay, a signed
  `start` with the same counter and one with an older counter were
  `Denied`, a signed `start` started it. A signed `upload blink.wasm
  --start` (3001) logged `new image active; stopping the payload that ran
  the old one`, then the signed start ran blink; a signed upload of
  `bench.wasm` (3002, 23 077 bytes, 1.85 s) staged while blink kept
  publishing `app/blink/state` until the commit. With a serial upload in
  progress, eight unsigned air commits got `InvalidRequest` (`another
  requester owns the transfer`) and the serial upload installed; with an
  air upload in progress, 49 serial unsigned commits were refused the same
  way and the air upload installed. A signed upload with a corrupted chunk
  failed its commit (`InvalidRequest`) with `bench` still running and
  `min_version` unchanged. The trust partition read back as two format-2
  records (seq 17 and 18, `min_version` 3005, counters 1793329532721 and
  1793329644857); after a reset the replay of counter 1793329644857 was
  `Denied`. Serial `stop`/`start` worked unsigned. After the full gate
  the gated build was flashed again and the refusals, staging, signed
  stop/start, replay and a signed `upload echo.wasm --start` (3006)
  repeated with the same results.
- [x] O20 The responder cache is bound to the request content: a spoofed
  request with a victim's `(peer, id)` and other content does not suppress
  the genuine request, which runs and gets its own result (also while the
  spoofed one is in flight); a genuine retransmission still replays without
  running the handler; digests separate key, body and their split; entries
  sharing a `(peer, id)` share the bounded LRU cache —
  `rpc::tests::o20_a_spoofed_request_with_the_same_id_does_not_suppress_the_genuine_one`,
  `o20_a_spoofed_request_in_flight_does_not_suppress_the_genuine_one`,
  `o20_request_digests_bind_key_and_body`,
  `o20_same_id_entries_share_the_bounded_cache`;
  `espnow::rpc::tests::o20_a_spoofed_request_with_the_next_id_does_not_suppress_the_genuine_one`;
  replay of retransmissions stays covered by O3 and O4.

### A/B firmware OTA (RP2350)

The RP base firmware on a Raspberry Pi Pico 2 (RP2350) replaces its own
firmware over the same USB CDC serial port and framing that carries
payloads, driven by `mwctl fw`. The RP2350 bootrom does the dangerous part:
two partitions of the partition table are linked as an A/B pair, the
bootrom boots the valid image with the higher version, and an image
flagged try-before-you-buy (TBYB) is booted only by a flash-update reboot,
on trial, until the firmware calls the bootrom's explicit buy within the
watchdog window; otherwise the next boot skips it and the previous image
runs. The references are the RP2350 datasheet's bootrom chapter (§5.1
"Bootrom concepts", §5.4 "Bootrom APIs", §5.9 "Metadata block details");
the PDF was not available while this was written, so every encoding was
taken from the pico-sdk headers that the datasheet tabulates
(`boot/picobin.h`, `boot/bootrom_constants.h`, `pico/bootrom.h`,
`embedded_start_block.inc.S`), and the behaviours that could not be
checked are listed below as assumptions to verify on hardware.

The Pico 1 (RP2040) bootrom has no partitions, versions or TBYB, so it is
out of scope by design: `mwctl` refuses an RP2040 UF2 and the RP2040
firmware does not answer `sys/fw/*`.

Everything decidable on the host lives in `middleware::fw_ota` (always
built, `no_std`, no heap): the `sys/fw/*` wire format (`wire`), the pure
state machine `FwUpdate` (`machine`), the IMAGE_DEF parser (`picobin`), the
persisted record (`record`) and the hardware seam `FwPlatform`
(`platform`). The shell `FwService` (`service`, feature `trust`) runs a
request against a platform. `fw_ota::sim` (feature `fw-sim`, host only) is
an in-memory model of the RP2350 bootrom and flash that implements
`FwPlatform`, so the whole lifecycle, power cuts included, is tested on
the host; mwctl's fake device runs the real `FwService` on it.

**Protocol.** Seven keys, all integers little-endian (the byte layouts are
in the `fw_ota` module docs and `wire::FwInfo`):

| key              | request body                         | response |
|------------------|--------------------------------------|----------|
| `sys/fw/info`    | empty                                | state, running slot, each slot's version and TBYB flag, the anti-rollback floor, node id, the update in progress (36 bytes) |
| `sys/fw/begin`   | image length, version, SHA-256 (40 bytes) | the target slot (1 byte), always the inactive one |
| `sys/fw/chunk`   | offset, 1 to 512 bytes               | empty |
| `sys/fw/commit`  | empty, or an Ed25519 signature (64 bytes) | empty |
| `sys/fw/reboot`  | empty                                | empty; flash-update reboot about 100 ms later |
| `sys/fw/confirm` | empty                                | empty; explicit buy |
| `sys/fw/abort`   | empty                                | empty |

The version is the image's IMAGE_DEF `major << 16 | minor`; it must exceed
both the persisted `min_version` and the running image's version, and the
device installs an image only as the version its own IMAGE_DEF declares,
so the bootrom's A/B choice and the anti-rollback floor always agree.
Chunks are 512 bytes at multiples of 512 (the last one shorter), in any
order; a chunk already received is acknowledged and not written again; a
misaligned, overlapping or out-of-range chunk is refused. The commit
signature uses the payload signing key pinned by `sys/trust/claim` and
covers the 64-byte message `"mw-firmware-v1\0"`, length, version, target
slot, the device's 8-byte node id and the image's SHA-256, so a signature
is good for one image, one version, one slot of one device and never for a
payload or a control request (different tags). An unclaimed device
accepts any commit (trust on first use, as for payloads). Every request is
idempotent on resend, and a refused request leaves the state unchanged,
except a commit whose image fails verification, which abandons the
transfer.

**State machine.** Idle goes to Receiving on `begin` (a repeated
identical `begin` resumes, any other restarts). When every chunk has
arrived, `commit` checks the version and the signature, then the device
hashes what it holds and reads the IMAGE_DEF: the hash must match and the
image must be an RP2350 executable flagged TBYB, without an OTP rollback
version, of the declared version, with a block of its metadata loop in
the first sector's last page (the sentinel, below). The state is then
Verified; the device persists `min_version` and the pending update, writes
the image's first sector, and is Committed. `reboot` (only when Committed)
asks the bootrom for a flash-update reboot into the new slot. That boot is
a Trial (the bootrom reports a buy pending); `confirm` (only on trial, and
`Unavailable` until the firmware's own self-test passed) buys the image
and the state is Confirmed. A trial that ends without a buy (watchdog,
reset, power cut, or `abort`, which reboots normally) comes back in the
old slot as RolledBack. `abort` also abandons a transfer or a committed
update (erasing the new slot's first sector). Verified is transient: it
is where a commit stays when installing failed, and another commit
retries.

**Where the image goes.** Flash is erased in 4 KiB sectors, each just
before its first chunk is written (computed from the received-chunk
bitmap alone). The first sector, which holds the image's first metadata
block, is erased at `begin` and its chunks are kept in RAM until a commit
has passed every check and the record is saved; only then is it written.
So the inactive slot never holds a bootable image that was not verified
and authorized, and the running slot is never erased or written (the
shell refuses any effect on it before touching flash).

**Sentinel block.** The bootrom's explicit buy erases the image's first
sector and programs it again with the TBYB bit clear, page by page. A
power cut part way would leave the first pages (an IMAGE_DEF that is no
longer TBYB) and an erased tail: with the whole block loop in those first
pages the bootrom would boot a torn image. The power-loss test found this.
An updatable image therefore carries a second, empty block in the last
256-byte page of its first sector (from offset 0xF00), linked into the
loop, so the loop closes only when the sector is complete again and a
torn buy leaves the slot without a valid image. `picobin::image_def_block`
and `picobin::sentinel_block` build both blocks; the device and `mwctl`
refuse images without the sentinel.

**Power loss.** Every state is recovered from flash and the bootrom at
boot (`FwUpdate::boot`): with nothing pending the state is Idle; with an
update pending and the bootrom reporting a buy pending it is Trial; if the
pending slot is the one running (bought, record not yet settled) it is
Confirmed and the record is settled; if the reboot had been requested and
the old slot runs, it is RolledBack and the record is settled; if the
reboot had not been requested it is Committed when the slot still hashes
to the committed image, else Idle with the slot's first sector erased. A
commit's version is used up once its record is saved, even when the update
does not complete, so a captured signed commit can never be replayed.

**Host.** `mwctl --port <PATH> fw info | fw update <IMAGE> [--key <KEYFILE>]
[--version MAJOR.MINOR] [--no-reboot] | fw reboot | fw confirm | fw abort`.
The image is a UF2 (RP2350 families, reassembled from the flash base; an
RP2040 UF2 is refused) or a raw binary; an ELF is refused with the
`picotool` and `objcopy` commands that convert it. The version comes from
the image's IMAGE_DEF; `--version` is only a cross-check. `fw update`
refuses locally an image the device would refuse, sends every chunk with
progress (a lost reply is resent and deduplicated), signs the commit for
the slot and node id the device reported, reboots, reopens the same port
path for up to 12 s (it never scans), waits for the trial and confirms it,
retrying while the self-test is still running. It waits up to 15 s for
`sys/fw/commit` (the device hashes the whole image) and 5 s for
`sys/fw/begin` and `sys/fw/confirm` (sector erases).

- [x] Y1 The `sys/fw/*` requests and the `sys/fw/info` response encode and
  parse symmetrically; every other body length is `InvalidRequest`, an
  unknown `sys/fw/` key `NotFound`, any other key is not the updater's;
  a 512-byte chunk request fits one serial frame —
  `fw_ota::wire::tests::y1_commands_round_trip_through_parse`,
  `y1_parse_refuses_bad_bodies_without_panicking`, `y1_info_round_trips`;
  `fw_ota::tests::y1_slots_and_sizes`.
- [x] Y2 The IMAGE_DEF parser follows a block loop from the first 4 KiB
  (bounded blocks, bounded loop length), returns the last IMAGE_DEF with
  its flags, version (and rollback version) and the loop's highest block
  in the first sector, and treats any malformed metadata as no image,
  never panicking —
  `fw_ota::picobin::tests::y2_block_built_here_parses_with_version_and_tbyb`,
  `y2_two_block_loop_like_the_pico_sdk`, `y2_rollback_version_is_read`,
  `y2_malformed_metadata_is_no_image`, `y2_random_metadata_never_panics`,
  `y2_sentinel_block_closes_the_loop`, `y2_read_errors_propagate`.
- [x] Y3 The transfer targets the inactive slot, refuses an image larger
  than the slot or not newer than the floor, accepts aligned chunks in any
  order once each, refuses misaligned, overlapping, out-of-range and
  wrong-length chunks without changing state, erases each sector once on
  its first chunk and stashes the first sector, resumes on an identical
  `begin`, and abandons the transfer when verification fails (hash,
  missing or wrong IMAGE_DEF, not TBYB, rollback version, version
  mismatch) — `fw_ota::machine::tests::y3_happy_path_reaches_committed_with_sector_erases_computed`,
  `y3_chunks_are_idempotent_and_bounded`,
  `y3_begin_targets_the_inactive_slot_and_checks_size_and_version`,
  `y3_verification_failures_abandon_the_transfer`,
  `y3_chunk_set_counts_and_sectors`.
- [x] Y4 The signed message is the 64-byte layout above with its own tag;
  a claimed device accepts a commit only with a signature by the pinned
  key over exactly this length, version, slot, node and hash (strict
  verification), an unclaimed one accepts any commit, and a build without
  `trust` refuses every commit of a claimed device —
  `fw_ota::wire::tests::y4_signed_message_layout`,
  `fw_ota::machine::tests::y4_claimed_devices_need_a_signature_binding_slot_node_and_version`
  *(trust)*, `y4_without_crypto_a_claimed_device_refuses_every_commit`
  *(no features)*.
- [x] Y5 `reboot` is accepted only when committed, `confirm` only on trial
  (`Unavailable` before the self-test passed, idempotent once confirmed),
  and `abort` abandons a transfer or committed update, reverts a trial
  and is a no-op otherwise —
  `fw_ota::machine::tests::y5_reboot_confirm_and_abort_follow_the_state`.
- [x] Y6 The boot reconciliation maps every combination of record and
  bootrom state to the table under "Power loss" —
  `fw_ota::machine::tests::y6_boot_reconciles_every_record_with_the_bootrom_state`.
- [x] Y7 On the bootrom model, through `FwService` and the wire format: an
  update installs into B, boots on trial, is confirmed (TBYB cleared) and
  then boots normally, and the next update goes into A; a trial without a
  confirm rolls back and its version cannot be replayed; `abort` reverts a
  trial and discards a committed update; refused requests (early reboot
  or confirm, old version, oversize, unsigned or wrongly bound
  signatures) never touch the running slot and leave no image in the
  other; a bad image or corrupted flash fails the commit with nothing
  persisted; resent requests are idempotent —
  `fw_ota::sim::tests::y7_full_lifecycle_updates_both_slots_in_turn`,
  `y7_trial_without_confirm_rolls_back_and_its_version_is_used_up`,
  `y7_abort_rejects_a_trial_and_abandons_transfers`,
  `y7_refusals_leave_the_running_image_alone`,
  `y7_corrupted_flash_or_a_bad_image_fails_the_commit`,
  `y7_resent_requests_are_idempotent` *(fw-sim)*.
- [x] Y8 A power cut at every mutating operation of a complete update
  (sector erases and writes, the record saves, the reboot request, the
  bootrom's buy and the boot-time settling) leaves a device that boots,
  boots only the factory image or a bought new one, starts the updater,
  and completes the update when the host retries —
  `fw_ota::sim::tests::y8_power_loss_at_every_operation_is_recoverable`,
  `y8_power_loss_while_settling_at_boot` *(fw-sim)*.
- [x] Y9 `mwctl fw` loads UF2 and raw images and refuses ELF, RP2040,
  non-TBYB, sentinel-less and mismatched images with an explanation;
  parses its commands; updates, reboots and confirms a fake Pico 2
  running the real updater on the bootrom model, with progress, signed
  commits, lost replies resent, refusals explained, confirm retried while
  the self-test runs, and abort on trial rolling back; prints `fw info`;
  waits longer for the slow requests —
  `mwctl` `fw::tests::y9_images_load_from_bin_and_uf2_and_are_checked_like_the_device`,
  `y9_versions_parse_as_major_minor`,
  `y9_update_reboot_and_confirm_against_the_bootrom_model`,
  `y9_refusals_are_explained`,
  `y9_lost_replies_are_resent_and_the_device_deduplicates`,
  `y9_abort_on_trial_rolls_back`; `cli::tests::y9_parses_fw_commands`;
  `report::tests::y9_fw_info_names_slots_versions_and_progress`;
  `link::tests::timeouts_extend_begin_only`.
- [x] Y10 The persisted record (60 bytes: magic, format, flags, slot,
  sequence number, `min_version`, the pending update's version, length and
  hash, CRC-32) round trips, every single-bit error and an erased sector
  read as no record, the newer of two copies wins, and a save that would
  lower `min_version` is detected —
  `fw_ota::record::tests::y10_records_round_trip_and_reject_damage`,
  `y10_newest_takes_the_higher_sequence_and_floors_never_drop`.
- [x] Y11 `fw_ota` is always built (its declarations carry no cfg gate);
  the RP2350 sets (no features, `trust`, `trust,serial`,
  `trust,serial,postcard`) build for `thumbv8m.main-none-eabihf` with no
  cloud dependency and no host feature; `fw-sim` builds on the host and
  is a host feature that no embedded set enables; mwctl's shipped build
  uses no middleware feature (the model is a dev-dependency) —
  `scripts/check-features.sh` (Y11 lines).

**RP2350 integration** (`firmware-rp/`, `rp_base::ota`, feature
`fw-update`, on in the `rp2350` build). The RP base firmware serves
`sys/fw/*` with `FwService` on `rp_base::ota::platform::RpPlatform`, an
`FwPlatform` over any NOR flash and a boot ROM seam (`rp_base::ota::rom::Rom`),
built for each request from borrows: the flash is the payload store's, lent
by the request service, and the ROM seam is owned by the backend
(`rp_base::ota::AbUpdate`). `AbUpdate::boot` runs `FwService::boot` once
at startup, before the request service opens the store; if it fails (most
often because the board has no partition table, so the boot ROM booted no
slot) every `sys/fw/*` request is answered `Unavailable` and the boot log
says why. The request service hands every `sys/fw/*` key to it before the
payload dispatcher, with the node id `sys/info` reports, the trust store's
root of trust and the self-test.

No `unsafe` is written and the only boot ROM function called is `reboot`.
embassy-rp 0.10 exposes `get_sys_info` and `explicit_buy` only as
`unsafe fn` (raw buffer pointers); rp235x-hal 0.4 has a safe `boot_info`
wrapper but cannot be linked beside embassy-rp (it forces its PAC's `rt`
feature, and both PACs then define the interrupt vector table
`__INTERRUPTS`). So the integration gets the same facts safely:

- the booted slot is read from the QMI's `ATRANS0` register (the boot ROM
  maps the booted partition at 0x10000000; the register's base is that
  partition's first sector), a safe register read through embassy-rp's PAC
  (feature `unstable-pac`);
- "buy pending" is the running image's own TBYB flag in its IMAGE_DEF in
  flash. The boot ROM launches a TBYB image only on a flash-update boot of
  its partition (otherwise it is an image condition failure), and the buy
  clears the flag, so a running image still flagged TBYB is exactly a trial;
- the explicit buy is done by the firmware: it reads the running image's
  first sector into a 4 KiB stack buffer, clears the TBYB bit of the
  IMAGE_TYPE item, and erases and programs that sector with embassy-rp's
  safe blocking flash inside `cortex_m::interrupt::free`, checks it read
  back, then stops the watchdog (embassy-rp's `Watchdog::stop`). That is
  the only effect of the ROM's `explicit_buy` that applies here: its
  downgrade erase of the other slot never applies (versions only grow) and
  neither does the OTP rollback version (images carry none, and the chip
  is not in secure boot). The image's first sector holds the vector table
  and the two metadata blocks but no code (`.text` starts at 0x1000), so
  nothing the CPU fetches is erased while interrupts are masked, and a
  power cut part way leaves the sentinel's loop open, so the other slot
  boots;
- `reboot_flash_update` is `rom_data::reboot(REBOOT_TYPE_FLASH_UPDATE, 100,
  0x10000000 + partition offset, 0)` (an XIP address, as picotool passes
  after a load) and `reboot_normal` is `REBOOT_TYPE_NORMAL` with the same
  delay; both return, so the reply leaves first.

The platform addresses slots by partition offset through the untranslated
window (see "RP base firmware"), bounds every access by the slot size,
refuses an erase or write of the running slot before touching flash
(defence in depth: the pure core never asks), erases one 4 KiB sector per
call so USB is serviced between sectors, pads a short final write with
`0xFF` and bounces unaligned reads. The record lives in two sectors of
unpartitioned space after slot B (0x2FE000): a save erases the sector not
holding the newest valid record and writes the new one there with the next
sequence number, fields first and magic last. Nothing in the firmware
feeds or starts the watchdog, so a hung trial image is reverted by the
boot ROM's trial watchdog if it arms one, and by any reset otherwise.

The self-test that gates `sys/fw/confirm` is `fw_update::SelfTest`: the
host has configured USB (embassy-usb's `Handler::configured`), the payload
store opened (its flash is readable and lends the flash to the updater)
and the trust record opened (the key that authorizes the next update is
readable). Until it passes, `confirm` is `Unavailable` and `mwctl`
retries.

**Image and partition table.** `build.rs` writes the image's first-sector
metadata into the linker script (`rp2350-image.x`, included by
`memory-rp2350.x`) from `rp_base::ota::image`: the vector table at 0x000,
the IMAGE_DEF block at 0x200 (IMAGE_TYPE flags 0x9021, an RP2350 Arm secure
executable with TBYB; VERSION `major.minor`), the sentinel block at 0xF00
linked into its loop, `.text` from 0x1000; embassy-rp's own IMAGE_DEF is
off (`imagedef-none`). The version is `build.sh rp2350 --version
MAJOR.MINOR` (environment variable `RP_BASE_FW_VERSION`), else the crate's
`major.minor`, and is also what `sys/info` reports. The partition table is
built in Rust from the flash map (`rp_base::ota::table`, rather than a
picotool JSON file, so the table, the linker script and the updater share
one map): one block at flash offset 0 with partition 0 "A" (sectors
0x002 to 0x17F) and partition 1 "B" (0x180 to 0x2FD, link type "A
partition", value 0), both accepting the `rp2350-arm-s` UF2 family, all
permissions everywhere (they only govern the ROM's own flash APIs and
picotool), and unpartitioned space accepting the `absolute` family. The
host tool `rp-image` (`firmware-rp/src/bin/rp-image.rs`, run by
`build.sh rp2350` after picotool has converted the ELF to a UF2) checks the
image as `mwctl fw update` and the device do and writes
`rp-base-rp2350-V-update.bin` and `-update.uf2` (the TBYB image for `mwctl
fw update`) and `rp-base-rp2350-V-factory.uf2` and `-factory.bin`: the
partition table at offset 0, the same image with only its TBYB bit cleared
(bought) in slot A, and erased pages at the start of slot B and of both
record sectors, in the `absolute` family, leaving the payload store and the
trust record as they are. `picotool info -a` on these files shows the
partition table (A at 0x2000 to 0x180000, B at 0x180000 to 0x2FE000, "B w/
0") and the image's two metadata blocks at 0x10000200 (image def, version,
"not bought" on the update image) and 0x10000F00 (ignored).

**Factory flashing** of a Pico 2, for version 1.0 (any version works; the
first update must be higher). First build with `firmware-rp/build.sh
rp2350 --version 1.0`, which leaves `rp-base-rp2350-1.0-factory.uf2` in
`firmware-rp/target/thumbv8m.main-none-eabihf/release/`. Then put the board
in BOOTSEL mode: hold the BOOTSEL button while plugging in USB (or, from
the previous rp-base, any way that reaches the boot ROM's USB mode); the
RP2350 drive and picotool see it. Optionally run `picotool partition info`
to see what table the board holds now (a board running the pre-A/B rp-base
has none). Load the factory UF2 with `picotool load --ignore-partitions -v
rp-base-rp2350-1.0-factory.uf2`, which writes every block at its absolute
address whatever table the board holds and verifies it, and start it with
`picotool reboot`; on a board without a partition table, dragging the
file onto the RP2350 drive does the same. `picotool partition info` (in
BOOTSEL again) then lists partitions A and B. On the first boot the
firmware logs `fw: booted slot A, state idle, min_version 0.0` on
`sys/log`, and `mwctl --port <PATH> fw info` reports state idle, running
A, slot A 1.0 (bought), slot B empty, `min_version` 0.0. The payload store
and the pinned key, if any, are unchanged, so a claimed board still needs
`--key` for signed commits. To start from a clean board instead,
`picotool erase` before the load wipes everything, including the trust
record.

- [x] Y12 `FwPlatform` on the RP2350 as above: the booted slot from the
  translated base (no slot without a partition table, and the updater is
  then `Unavailable` while the payload side works); the trial flag from
  the running image's TBYB flag; slots bounded and the running one never
  erased or written; reads, erases and writes at physical offsets through
  the untranslated window; short writes padded and odd reads bounced; the
  record alternating between its two sectors with every power cut during
  a save leaving the previous record; the buy clearing only the TBYB bit
  in place with interrupts masked, then stopping the watchdog, idempotent,
  and a torn buy leaving the slot unbootable so the other one boots;
  flash-update reboots at the partition's XIP address; the self-test
  (USB configured, store and trust record open) gating confirm; and the
  whole lifecycle through `mwctl` and the request service on a model of
  the boot ROM's A/B choice: factory 1.0 in A, a signed update to 1.1 into
  B, trial, confirm, reboot into B, an update to 1.2 into A left
  unconfirmed and reset (rolled back to B, 1.2 used up), then 1.3 into A —
  `ota::tests::y12_slots_are_bounded_and_the_running_one_is_never_written`,
  `y12_the_record_alternates_sectors_and_survives_power_cuts`,
  `y12_explicit_buy_clears_tbyb_in_place_masked_and_stops_the_watchdog`,
  `y12_a_torn_buy_leaves_slot_b_unbootable_and_a_boots`,
  `y12_without_the_partition_table_the_updater_is_unavailable`,
  `y12_mwctl_updates_confirms_and_rolls_back_a_pico_2`,
  `y12_confirm_waits_for_the_self_test`,
  `y12_requests_reach_the_updater_and_unknown_fw_keys_are_not_found`;
  `ota::rom::tests::y12_the_translated_base_names_the_running_slot`;
  `flash::tests::y12_window_reads_through_the_untranslated_alias_and_writes_physically`;
  `fw_update::tests::y12_the_self_test_needs_usb_the_store_and_the_trust_record`
  (firmware-rp `cargo test --lib`).
- [x] Y13 The image and flash layout: the partition table makes the two
  equal slots an A/B pair (B linked to A, `rp2350-arm-s` accepted), with
  the record sectors outside both; every build's IMAGE_DEF is the 0x9021
  block with the build's `major.minor` at 0x200, linked to the sentinel at
  0xF00, with no code in the first sector; the linker script carries
  exactly those words; versions parse as `MAJOR.MINOR` only; the factory
  flash is the table plus the update image bought (one bit) in slot A and
  boots A; images `mwctl` refuses are refused here too; the UF2s
  reassemble to the images and the factory one erases slot B and the
  record but not the payload store or the trust record; and the image
  `build.sh rp2350` produced installs through `mwctl fw update
  --no-reboot` on the board model, reboots on trial, is confirmed and is
  then byte for byte the factory image of itself —
  `layout::tests::y13_rp2350_has_a_table_two_equal_slots_and_the_record_outside_them`,
  `v2_memory_x_flash_lengths_match_the_maps`;
  `ota::table::tests::y13_partition_table_makes_slots_a_and_b_an_ab_pair`;
  `ota::image::tests::y13_blocks_are_the_picobin_blocks_with_tbyb_and_the_sentinel_in_the_last_page`,
  `y13_linker_script_carries_exactly_the_block_words`,
  `y13_versions_parse_as_major_minor_only`;
  `ota::tests::y13_factory_flash_is_the_table_and_the_update_image_bought_in_slot_a`,
  `y13_images_mwctl_refuses_are_refused_here_too`,
  `y13_uf2s_reassemble_to_the_images_and_the_factory_one_erases_b_and_the_record`,
  `y13_the_built_update_image_installs_through_mwctl` (with
  `RP_BASE_UPDATE_IMAGE` naming the built `-update.bin` or `-update.uf2`;
  skipped without it). `picotool info -a` on the built files shows the
  table and the blocks as described above.

**Unreadable trust record.** The root of trust decides whether a commit
must be signed, so when the trust record cannot be read the firmware does
not treat the device as unclaimed: the request service hands the backend
no root of trust (`FwContext::trust` is `None`) and the backend refuses
`begin`, `chunk` and `commit` with `Unavailable` before the updater sees
them. `info` is read only. `abort` only abandons a transfer (erasing the
inactive slot's first sector) or reverts a trial to the image that booted
before, so it can only move the device back to firmware it already ran.
`reboot` only boots an image already committed, which was authorized
while the record was readable. `confirm` passes this rule for the same
reason, but the self-test requires the trust record open, so a trial that
boots with the record unreadable is never bought and reverts at the next
reset: the firmware that cannot read its root of trust never becomes
permanent.

- [x] Y16 With the trust record unreadable, firmware `begin`, `chunk` and
  `commit` (signed or not) are `Unavailable` and leave the inactive slot
  untouched, `info` and `abort` work, and a trial booted with the record
  unreadable cannot be confirmed (self-test) and rolls back on reset —
  `ota::tests::y16_an_unreadable_trust_record_refuses_firmware_installs`,
  `y16_a_trial_booted_with_the_trust_record_unreadable_is_never_bought`.

**Boot ROM questions.** Settled from the pico-sdk and picotool sources:
the flash-update reboot's `p0` is the XIP address of the partition start
(picotool's load passes `0x10000000 + start`); the A/B partition booted is
the partition the ROM maps at 0x10000000 (`ATRANS0`), which stands in for
`boot_info.partition`; a TBYB image is launched only on a flash-update boot
of its own partition (rp235x-hal's documentation of the boot diagnostic
`IMAGE_CONDITION_FAILURE`), which makes the TBYB flag the "buy pending"
bit; the explicit buy's downgrade erase and OTP rollback never apply to
these images. Open, for the hardware run (Y14): whether the ROM arms a
watchdog for a trial and with which period (16.7 s is from memory), and
whether embassy-rp's clock setup, which reprograms the watchdog's tick
generator to 1 µs from `clk_ref`, changes that period (nothing in the
firmware feeds or starts the watchdog); that the ROM uses the last
IMAGE_DEF of a block loop (these images have one); that the ROM compares
`major.minor` between A and B and boots the higher bought one; what the
ROM does with a flash-update reboot aimed at a slot holding no valid image
(the firmware never asks for one: `reboot` needs a committed, verified
image); whether `ATRANS0`'s size is exactly the partition's (only its base
is used); and that a power cut during the firmware's own buy leaves B
unbootable on silicon as in the model.

- [ ] Y14 The bootrom behaves as the model assumes, to verify on a Pico 2:
  a normal boot skips an unbought TBYB image; a flash-update reboot boots
  it (and maps its partition at 0x10000000); without a buy the watchdog
  reboot (if the ROM arms one; about 16 s, from memory of the datasheet)
  or any reset boots the other slot; the bootrom picks the higher
  `major.minor` between A and B when neither is TBYB; the firmware's buy
  (rewriting the image's first sector with the TBYB bit clear) makes the
  image boot normally afterwards; the last IMAGE_DEF of a block loop is
  the one used; and a power cut during the buy's rewrite leaves the slot
  unbootable thanks to the sentinel.
- [ ] Y15 End to end on a Pico 2 over USB CDC: `mwctl fw update` with a
  signed image installs into the inactive slot, the port comes back after
  the reboot within the reconnect window, the trial is confirmed, a later
  reset boots the new image, a trial left unconfirmed reverts, and power
  cuts during the transfer, after the commit and during the trial leave a
  device that boots and finishes the update on a retry.

### Updates channel (`updates/`, UP…)

Every signed update used to be pushed by hand (`mwctl`, `mw-update`) to one
node, signed for that node. The updates channel stores releases that
devices pull themselves. A release is signed **once** by the root key,
whose private half stays in its HSM (the TPM's `mw-release` P-256 key);
devices are provisioned once with the root public key through the existing
`sys/trust/claim`, and check every release themselves, so the server holds
no key and cannot forge one.

```
mw-release ──put publish──▶ zenohd (updates) ◀── mw-updates (store, PVC)
 (root, HSM)                  ▲  ws/ 7448 via Traefik (TLS)
                              │
             mw-updater ──wss://updates.<site>/zenoh── (Linux host)
                │ serial
                ├── MCU boards: sys/fw/* (A/B) and sys/loader/*
                └── posix-node (PTY): sys/loader/*
```

Keys, one prefix per ACL grant: `@mw/updates/latest/<channel>/<target>`
(newest `[cert][sig]` of each kind), `@mw/updates/img/<sha256>/<offset>`
(64 KiB chunks), `@mw/updates/publish/<channel>/<target>` (publisher puts
`[cert][sig]` and the image) and `@mw/updates/status/<node>` (updater
reports, JSON). The router's ACL is not `mw-service`'s mesh router: the
updates zenohd runs in its own cluster with a config `mw-updates
router-config` renders.

- [x] UP1 A software cert `kind (payload 1 | firmware 2) ‖ target ‖ channel
  ‖ version u32 ‖ len u32 ‖ sha256`, names as `[len u8][1..=32 bytes
  UTF-8]`; the target is the chip `sys/info` reports, or `any` for a
  payload. The root signs `"mw-release-v1\0" ‖ cert` with the claimed key's
  algorithm (Ed25519 or P-256, 64-byte signature) —
  `loader::release::tests::up1_cert_round_trips_and_rejects_bad_bytes`,
  `up1_release_message_is_tag_then_cert`, `up1_targets`.
- [x] UP2 `sys/loader/commit` and `sys/fw/commit` accept `[cert][sig]`
  (at least 109 bytes) beside the per-device forms (68 and 64 bytes);
  anything else, a truncated cert or a trailing byte, is `InvalidRequest` —
  `loader::release::tests::up2_commit_bodies_of_both_forms`,
  `fw_ota::machine::tests::up3_firmware_release_cert_for_this_chip_needs_no_node_or_slot`.
- [x] UP3 A claimed device accepts a cert only when the pinned key signed
  it, its kind is the one of the key it came on, its target is the device's
  chip (`any` for payloads only), its length and sha256 are the transferred
  image's, and its version is above the floor (payload: the trust state's
  `min_version`, which it then raises; firmware: the larger of the record's
  floor and the running image, and equal to the version `begin` declared).
  A firmware cert names no node or slot: the device picks its inactive
  slot. Library code, so every firmware and the posix-node get it —
  `loader::release::tests::signed::up3_payload_cert_accepted_and_raises_the_floor`,
  `up3_payload_cert_denials` (wrong target, sha, length, downgrade, replay,
  firmware kind, other key, a field changed after signing),
  `up3_p256_root_signs_certs`,
  `fw_ota::machine::tests::up3_firmware_release_cert_for_this_chip_needs_no_node_or_slot`;
  esp-base, rp-base and imxrt-base host tests pass with the cert path.
  Not yet on hardware: a board installing a cert commit.
- [x] UP4 Publisher: `mw-release publish --channel C --target T --kind
  fw|payload [--version V] (--key FILE | --pkcs11 LABEL) FILE` builds the
  cert (firmware: the image as the device receives it, a UF2 converted,
  with its own IMAGE_DEF or RT header version), signs it with the root
  (seed file or PKCS#11 token, as `mwctl`), puts it, and waits until
  `latest` lists it — `keys::tests::up4_keys_render_and_parse`,
  `wire::tests::up4_latest_and_publish_round_trip`, `tests/e2e.rs`,
  `tests/softhsm.rs`: `softhsm_root` (a P-256 root generated in SoftHSM
  signs; the store and a P-256-claimed posix-node accept) *(mw-updates)*.
  `mw-release` lives in the updates crate rather than mwctl (the updates
  crate depends on mwctl).
- [x] UP5 Server `mw-updates`: a Zenoh client of the updates router with a
  store on its volume (`images/<sha256>`, `certs/<channel>/<target>/<kind>.cert`,
  written to a temporary name and renamed, image first). A publish is
  stored only when the cert verifies against the root public key, its
  channel/target are the key's, the image matches, a firmware cert names
  one chip, and the version is above the stored one; then the new `latest`
  is put. A stored cert that no longer verifies is not served —
  `store::tests::up5_publish_stores_and_serves_the_latest_of_each_kind`,
  `up5_publish_refusals`, `up5_a_cert_file_that_no_longer_verifies_is_ignored`
  *(mw-updates)*.
- [x] UP6 Updater `mw-updater` (Linux, `nix/updater.nix`): env
  `MW_UPDATES_HOST` (the channel is `wss://<host>/zenoh` through
  `WsBridge`), `MW_UPDATES_ADDR`, `MW_UPDATES_ENDPOINT`,
  `MW_UPDATES_CHANNEL`, `MW_UPDATES_ROOT_KEY`, `MW_ZENOH_CREDENTIALS`,
  `MW_UPDATER_DEVICES` (serial ports), `MW_UPDATES_POLL` (3600 s). A pass
  at start, every poll and on every `latest` put: per device, firmware then
  payload, installing only on devices claimed by the root, a root-signed
  cert for the chip **and the updater's own channel** (the server is not
  trusted to keep channels apart), above the device's floor, never
  mid-update; the image hash is checked before anything is sent.
  Payloads: begin, chunks, cert commit, start; a commit resent after it
  took (the link timed out on a slow store) is refused `InvalidRequest`,
  so the updater then reads the trust floor back and starts the payload
  when it equals the release's version. Reports to
  `@mw/updates/status/<node>`, the node being the credentials' user —
  `updater::tests::up6_payloads_install_above_the_trust_floor_only_on_root_claimed_devices`,
  `config::tests::up6_updater_config_parses_with_defaults`,
  `up6_updater_config_errors_name_the_variable`,
  `tests/install.rs`: `up6_a_commit_resent_after_it_took_still_installs_and_starts`,
  `tests/e2e.rs`:
  `up4_up8_publish_pull_install_refuse_downgrades_and_forgeries` (into a
  real posix-node over its local link; installed and running, then up to
  date, then v11) *(mw-updates)*.
- [x] UP7 Firmware: `sys/fw/begin`, chunks, cert commit, `reboot`; the port
  is reopened until the board answers, then `confirm` when it runs the new
  slot on trial, or `rolled-back` —
  `updater::tests::up7_firmware_installs_above_running_and_floor_and_never_mid_update`
  *(mw-updates)*. Not yet run against a board (the install path is
  `mwctl`'s `fw_update` with `UpdateOptions::release`).
- [x] UP8 The updates router: `router` mode, `tcp/0.0.0.0:7447` (the
  server) and `ws/0.0.0.0:7448` (clients via Traefik), `usrpwd`, default
  deny, and grants per role: server answers `latest/**`, `img/**`,
  subscribes `publish/**`, `status/**`, puts `latest/**`; publisher puts
  `publish/**`, queries `latest/**`; updater queries `latest/**`,
  `img/**`, subscribes `latest/**`, and puts only `status/<its own
  username>` (one subject and rule per updater). The server logs status
  text escaped. Enforced end to end: an updater's put on `publish` (of a
  root-signed release) changes nothing, its report under another name is
  dropped; no or wrong credentials, no session —
  `router::tests::up8_router_config_parses_and_is_deterministic`,
  `tests/e2e.rs`: `up4_up8_publish_pull_install_refuse_downgrades_and_forgeries`,
  `up8_no_credentials_no_session` *(mw-updates)*.
- [x] UP9 Host only: no embedded set depends on `mw-updates`; it enables
  `trust` and no other embedded feature; `zenoh` never implies `zenoh-ws`
  — `scripts/check-features.sh` (UP9).
- [ ] UP10 Homelab: the deployment repository's own `updates.yaml` for the
  site (zenohd with the rendered config from a Secret, `mw-updates` with a
  2 Gi PVC, a Traefik Ingress for `updates.${SITE_HOST}` path `/zenoh` to
  the ws port with a `letsencrypt` certificate, a NetworkPolicy admitting
  only Traefik to it); images `localhost/mw/zenohd` and
  `localhost/mw/mw-updates` preloaded by that host's NixOS
  configuration. Evidence pending: the
  WS upgrade answering on `https://updates.<site>/zenoh`, a payload
  published from the workstation with the TPM root and installed by
  `mw-updater` on a Linux host, then a firmware release confirmed on a
  board.

Not in scope now: `zenoh_lite` over WebSocket (WS4), pulls from the
browser, and self-update of the Linux host's own OS.

### The browser's endpoint onto the mesh (`wsgw/`, WG…)

A page cannot be a mesh peer: no sockets to give a zenoh client, no way to
present a client certificate from a non-extractable `CryptoKey`, and a
reverse proxy in front of the router would replace a default-deny ACL with
whatever the proxy decides. `mw-wsgw` terminates the browser's connection
and speaks the mesh on its own behalf, as a zenoh **client** holding a
normal `tool-<name>` identity. The rejected alternatives are recorded in
aluda's `docs/fleet-rung.md` §10.1–10.3; what it is, how it is configured
and what a deployment must add is `docs/wsgw.md`.

The property the design exists for: **it never signs anything**. The commit
and binding signatures are made in the page by a key the page cannot read
and pass through opaque — the endpoint parses a frame only far enough to
read a key and a correlation id. A compromised endpoint can deny service,
read telemetry and lie to the operator; it cannot change what a node runs.

- [x] WG1 Four key families are refused by classification and not by
  omission from a list — `sys/trust/**`, `sys/fw/**`, `sys/os/**`,
  `sys/cert/**` — so no configuration can open claiming, which needs
  physical presence. The last two also *cannot* cross this protocol: a root
  chunk is 64 KiB against a 1024-byte `MAX_RAW_FRAME` —
  `policy::tests::trust_fw_os_and_cert_families_are_never_forwarded`.
- [x] WG2 Every frame kind a page can send has its own decision — request,
  subscribe, publish — so none reaches the mesh gated only by the router.
  A page may publish exactly where it may read, and nothing under `sys/` at
  all — `policy::tests::a_page_may_publish_exactly_where_it_may_read_and_never_under_sys`,
  `policy::tests::a_key_not_on_the_list_is_refused_as_unlisted_not_as_never`.
- [x] WG3 Telemetry prefixes are matched **segment-wise**, as
  `key::Filter::Prefix` and the declared subscription both mean, so
  `app/robot` does not admit `app/robotics/x`; and the list is empty by
  default, because the router's ACL must grant the same expressions and a
  default wider than the ACL would be the one thing this allowlist must not
  be —
  `policy::tests::telemetry_is_subscribable_only_where_it_was_named_and_only_under_app`,
  `policy::tests::the_default_list_is_the_deploy_keys_and_the_read_keys_with_no_telemetry`.
- [x] WG4 A bearer token is checked in a fixed order with a distinct
  decision and HTTP status for each of eight refusals, and a provider that
  cannot be reached is `502` rather than a refusal of the user —
  `auth::tests::every_one_of_the_eight_refusals_has_its_own_decision_and_status`,
  `auth::tests::the_checks_run_in_the_brief_s_order`.
- [x] WG5 An `aud` claim is accepted as one string or an array of them
  (a realm emits both shapes), either `client_id` or `azp` names the
  client, and a missing member fails closed —
  `auth::tests::an_audience_is_one_string_or_an_array_of_them`,
  `auth::tests::either_client_id_or_azp_names_the_client`,
  `auth::tests::a_missing_member_fails_closed`.
- [x] WG6 No token, no part of one and no client secret can be printed:
  the secret is a wrapper with no `Debug` that reveals it, and a refusal
  never quotes what the page sent —
  `auth::tests::nothing_here_can_print_a_token_or_a_client_secret`,
  `proto::tests::no_refusal_quotes_what_the_page_sent`.
- [x] WG7 A browser cannot set a header on a WebSocket handshake, so the
  bearer is checked on a `POST` and buys a ticket: 32 bytes from the OS
  CSPRNG, single use, 30 seconds, bound to the node and to the token's
  expiry, with a per-subject quota so one caller's flood cannot spend
  anyone else's — `ticket::tests::redeeming_consumes_the_ticket_so_a_replay_finds_nothing`,
  `a_ticket_cannot_be_pointed_at_a_different_node`,
  `a_ticket_expires_at_its_ttl_and_not_before`,
  `one_subject_cannot_spend_everyone_elses_quota`,
  `a_session_deadline_is_clamped_rather_than_trusted`.
- [x] WG8 The session is opened by a versioned envelope, and the version is
  checked before the message and the message before the node, so a client
  from the future is told its version is unsupported rather than that its
  message is malformed —
  `proto::tests::the_version_is_checked_before_the_message_and_the_message_before_the_node`,
  `proto::tests::the_handshake_is_the_two_lines_the_brief_shows`.
- [x] WG9 The socket carries the product's own frame protocol, so the page
  reuses `web/src/device/client.ts` and `upload.ts` unchanged and there is
  exactly one implementation of the upload sequence. A maximal
  `sys/loader/chunk` is always one message; an over-long or undecodable run
  is counted and skipped **without desynchronising the stream** —
  `frames::tests::a_maximal_loader_chunk_is_always_one_frame`,
  `frames::tests::an_over_long_run_is_counted_and_skipped_and_the_next_frame_still_decodes`,
  `frames::tests::a_request_is_cut_out_of_a_stream_split_at_every_boundary`.
- [x] WG10 Every bound has a name and a number, and each takes an injected
  time so no test needs a timer: message size, frame size, requests in
  flight, request rate and burst, outbound queue, idle, session, handshake —
  `limits::tests::the_limits_are_the_numbers_the_brief_names`,
  `the_bucket_refills_at_the_documented_rate_and_no_faster`,
  `a_burst_is_exactly_the_documented_size_and_then_nothing`,
  `the_idle_clock_expires_at_the_boundary_and_not_before`,
  `in_flight_refuses_at_the_max_and_recovers_on_release`.
- [x] WG11 The endpoint does not retry. A query that times out is reported
  to the page, which holds one correlation id across its own attempts and
  decides for itself — because a resent `sys/loader/commit` is a replay the
  node refuses, and reporting that refusal would turn a succeeded deploy
  into a reported failure (the defect fixed in "A resend reuses its
  request's correlation id"). Stated where the decision lives,
  `mesh`'s module docs; there is no retry to test for.
- [x] WG12 Both gates are silent — the router's ACL and the node's
  `keys_served` — so the endpoint probes its node once at startup and
  reports per key whether it answered, and logs the subscription
  expressions it declared rather than one wider one that would look fine
  and deliver nothing. Measured: 220 samples in 30 s on a granted
  expression, 0 on a wider one, same publisher, same window —
  `mesh::tests::the_response_buffer_holds_the_largest_frame_the_protocol_carries`
  and the integration test.

Measured on loopback through a real `zenohd` 1.10.1 and a real
`mw-posix-node`, **release builds both ends**, 10 ms between requests:
round trip through the endpoint mean 1.014 ms, p95 1.847, p99 2.304, max
3.261; the same query with no WebSocket hop 1.024 mean; the hop alone
0.366; one-way telemetry 1.065. Debug builds read four times worse and it
is codegen, not the transport. No rung is claimed from those numbers: a
closed loop against the goldens has not been run through the endpoint, and
`docs/wsgw.md` §7 says so.


### Linux A/B root (OS, `os_ab`, `sys/os/*`)

The KD240 (Kria, `linux-aarch64`) runs NixOS from an A/B card (the lathe
repo's `kd240/nix/ab.nix`): two raw squashfs slots, a FAT boot partition with
`boot.scr`, and two CRC-32 boot-state sectors in the gap before the first
partition. Until now nothing updated that root. This section is the update:
the same root key, channel and cert as the MCU payloads and firmware
(UP1–UP3), a third `CertKind`, and a protocol that mirrors `sys/fw/*`.

- [x] OS1 `CertKind::Os = 3` (`os`): a root-signed release for one target
  (`linux-aarch64`, or the board's name). A payload or firmware cert never
  installs a root, and an Os cert never installs anything else (the
  `accept_cert` and `authorize` checks compare the kind). `mw-release publish
  --kind os` takes a squashfs image (`hsqs` magic). *(middleware
  `loader::release` tests `up1_os_kind_round_trips_and_is_named`,
  `up1_targets`; updates `up8_linux_root_installs_above_its_floor_and_never_mid_update`)*
- [x] OS2 The boot state, `src/os_ab/bootstate.rs`, byte for byte what the
  lathe's `boot.scr` reads and writes: `BootState` (`active`, `try`, `tries`,
  `seq`), CRC-32 over the text, the newest valid copy wins, a write goes to
  the other copy with `seq + 1`. The same vectors as the lathe's
  `fleet/proto/src/bootstate.rs`, and `boot.scr`'s decision
  (`choose_boot`: count a try down, boot it; else boot `active`) is modelled
  so a host test runs a trial and a rollback. *(middleware `os_ab` tests: 16)*
- [x] OS3 **The anti-rollback floor is not in the boot-state sector.** The
  plan asked for a `min_version` there; `boot.scr` re-exports only its five
  keys when it writes a try (`env export -t ab_active ab_magic ab_seq
  ab_tries ab_try`), so a sixth key would be dropped on the first try. The
  floor, and the version of the root in each slot, live in posix-node's
  record file (`<state>/os-record`, 32 bytes, CRC-32, written by rename,
  refused when corrupt: a node that cannot read its floor does not update).
- [x] OS4 The wire, `src/os_ab/wire.rs`: `sys/os/{info,begin,chunk,commit,
  reboot,confirm,abort}` with the `sys/fw` body layout (`begin`
  `[len][version][sha256]` → `[slot]`; `chunk` `[offset][data]`; `commit`
  `[cert][sig]`), a 64 KiB chunk, and `sys/os/info` as 20 bytes
  (`running`, `state`, `target`, `running_version`, `floor`,
  `capacity`). *(middleware `os_ab::wire` tests: 5)*
- [x] OS5 The node, `posix-node/src/os.rs`: `begin` writes only the
  inactive slot and refuses the committed one; `chunk` writes at its offset
  and acknowledges a resend; `commit` reads the slot back and compares its
  SHA-256, and on a claimed device needs the root-signed `Os` cert for this
  target with the same length, hash and a version above the floor
  (`verify_cert`); the record (floor, versions, ready slot, control counter)
  is saved before the reply. `reboot` writes one try of the ready slot into
  the boot state and asks for a reboot (`systemctl --no-block reboot` through
  polkit); `confirm` from a trial writes it as active; `abort` drops a
  transfer or a ready slot, and from a trial writes the old slot back and
  reboots. A trial that never confirms is booted over by `boot.scr` (the
  count runs out), and `info` reports `rolled back`. *(posix-node `os::tests`:
  11, including mwctl's signed `os reboot` / `os confirm` against the node
  over a link, the file-backed card checking the boot state at LBA 4096 and
  6144, and network control refused without the pinned key)*
- [x] OS5a **Control requests are authenticated on the network.** `reboot`,
  `confirm` and `abort` change what boots, so over the network on a claimed
  node they take a `SignedControl` (`ControlOp::OsReboot|OsConfirm|OsAbort`,
  codes 6–8) by the pinned key, with a counter above the last accepted one
  (`TrustState::accept_control`); the counter is saved with the record. The
  target is `control_target(node)`, the same six bytes `mwctl` signs for a
  Zenoh node (`zlink::target`, pinned by a test). Over the local serial port
  they take no signature: serial is physical access, and it is the path that
  re-provisions the key (`sys/trust/claim`). An unclaimed node takes them
  unsigned over the serial port (trust on first use, as for `sys/fw`); over
  the network see OS5b. `begin` and `chunk` need no
  signature: they write only the inactive slot, and `commit` (the root cert)
  is the authority for what gets installed. *(`os_ab::wire` tests, posix-node
  `network_control_needs_the_pinned_key_and_a_new_counter`)*
- [x] OS5b **Over the network only a claimed node changes its root.** With
  no pinned key nothing authenticates a Zenoh request, so an unclaimed node
  (or one whose trust record cannot be read) answers `sys/os/info` there and
  refuses `begin`, `chunk`, `commit`, `reboot`, `confirm` and `abort`
  (`Denied`); the serial port still takes them. Claim the node first (over
  serial), then `mwctl os update` over the LAN. On a claimed node a network
  `begin` for another image does not replace a transfer that moved in the
  last 60 s, for at most 10 min from its `begin` (`Unavailable`; the same
  `begin` resumes it; a signed `abort` clears it), so an anonymous peer
  cannot cut an update short. Chunks are not authenticated: a peer on the
  network can still delay an update (hold the transfer, send wrong chunks
  that fail the hash at `commit`), never install one. Closing that needs a
  signed `begin` and authenticated chunks (a wire change, not done). The node serves the seven keys per node
  over Zenoh when it has a root, straight to its controller (posix-node
  `sysnode.rs`, as `sys/cert/*`): beside the gateway's allowlist, not in
  it, because a chunk is 64 KiB and the gateway's frames are 1 KiB; the
  wait is the caller's deadline, at most 15 min (`commit` hashes the slot).
  *(posix-node `an_unclaimed_node_takes_only_info_over_the_network`,
  `a_network_begin_does_not_replace_a_transfer_under_way`, `sysnode::tests`,
  `pn20_a_root_is_written_and_committed_over_zenoh`)*
- [x] OS5c **Claiming over SSH** (posix-node `provision.rs`), for a host
  with no local serial port (a PC on the LAN), which OS5b would otherwise
  leave with no way to take a root. Two steps: `sys/trust/propose` over the
  network (body: the public key as hex, what `mwctl key pub` prints; `mwctl
  request sys/trust/propose <hex>`) keeps the key as *pending* in the state
  directory (`trust-pending`, 0600) and answers its fingerprint (the first
  8 bytes of SHA-256 over the key, hex); a pending key pins and authorises
  nothing. While one is pending, a proposal of another key is refused
  (`Unavailable`; the same key is answered again), so the pending key cannot
  be swapped under the operator; `trust clear` (root) drops it. A claimed
  node refuses (`Denied`). Then root on the machine runs `mw-posix-node trust
  accept <fingerprint>` (NixOS: `sudo mw-posix-node-trust accept ...`): the
  fingerprint is for the operator's eyes, the accept file (`trust-accept`)
  carries the whole confirmed key, and the node, looking once a second
  while a key is pending, pins the pending key through its local claim path
  only when it is that key byte for byte, then removes both files (anything
  else is logged and claims nothing). Root on the machine stands for
  physical access, as the serial port does. The state directory belongs to
  the node's user, so the root CLI follows no link there: the pending key
  is read with `O_NOFOLLOW` (a regular file of a key's size), the accept is
  written through an exclusively created temporary file renamed into place.
  Served per node over Zenoh (direct, as `sys/cert/*`); never through
  `gw/sys` (`sys/trust/*` is `Never` there). *(posix-node `provision::tests`,
  `pn21_a_key_proposed_over_zenoh_is_pinned_once_accepted_on_the_machine`)*
- [x] OS6 Host tools: `mwctl os info|update <IMAGE> [CERT] --version N|reboot|
  confirm|abort`, over any link (serial, Zenoh, UDP). `os update` writes and
  commits; `os reboot`, `os confirm` and `os abort` take `--key` or `--pkcs11`
  and sign over Zenoh (required there, as for `fw`). The trial is separate
  from the write, so an operator or a script waits for the trial before it
  confirms. *(mwctl `cli` tests; posix-node `os::tests` for the signed path)*
- [x] OS7 **A root goes over a bulk link, never the console, and is installed
  by an operator.** The serial console is 115200 baud: a gigabyte takes about
  70 hours, so a root goes over Zenoh (the node's `MW_ZENOH_LISTEN`) or UDP.
  `mw-updater` does not install roots: it holds the root public key, not a
  signing key, and a root needs signed control to boot and confirm. Its pass
  reports an `Os` release as `skipped` (decision rules unchanged, `up8`).
  `just provision os <image> <cert> <version>` (`tests/hil/os_update.py`) does
  the install over the LAN with the operator's key (`MW_HIL_KEY` or
  `MW_HIL_PKCS11`).
- [ ] OS8 **On the board: not yet.** The first `kd240-ab` card has to boot
  (U-Boot 2025.01's `crc32`/`cmp.l` in `boot.scr` and the initrd's squashfs
  store mount are untested; see the lathe repo's `nix/ab.nix`). Until it
  does, the root path is verified in the host simulation only, and the
  NixOS side (`services.mw-posix-node.osSlots`, `osState`, the `disk`
  group, the polkit rule) is written but not deployed.
- [x] OS9 Options, `nix/posix-node.nix`: `osSlots` and `osState` (both or
  neither: an assertion), `MW_POSIX_NODE_OS_*` (`OsConfig`:
  `slots`, `state`, `cmdline` for `emco.slot=`, `reboot`, `none` to turn the
  reboot off). With `osSlots` the node joins `disk` and loses
  `PrivateDevices`. *(posix-node `config` tests: 2)*

### KD240 detection on the LAN and USB (`tests/hil`, DNS-SD)

- [x] KD1 A posix-node with `services.mw-posix-node.listen` (default
  `tcp/0.0.0.0:7447`, `MW_ZENOH_LISTEN`) announces `_mw-node._tcp` on the link
  (`posix-node/src/dnssd.rs`). The HIL reads it: `scripts/mdns-browse.py`
  has `browse(seconds, type)` and `--json`, and `boards.discover` turns each
  instance into a Zenoh board (`tcp/<ip>:<port>`, node = the instance label),
  merged with scouting and `MW_HIL_LAN` by node id. `--mw-no-mdns` and
  `provision.py --no-mdns` leave it out. *(tests/hil `test_parsers`:
  `dnssd_*`)*
- [x] KD2 The KD240 console is a USB board: `0403:6011` is also the
  Colorlight's FT4232H, so `UsbKind` matches the product string and the
  interface (`KD Carrier Card`, interface 01 = FT4232H channel B = `ttyPS1`).
  The Colorlight's ports are never probed. *(`test_kd240_console_*`)*
- [x] KD3 `just discover` lists the LAN and the USB in one numbered list
  (JC2), the KD240's console and its LAN node among them, each followed by
  its board (from its manifest) and its `os info`; the console gets one
  300 ms probe, and `MW_HIL_KD240_WAIT_S` restores a wait for a board that
  is still booting (JC10). `just provision` skips a `linux-*` board with
  "deploy with `just provision os`" instead of failing. *(tests/hil
  `test_discover`: `test_kd240_details_are_part_of_the_listing`,
  `test_kd240_console_gets_one_short_probe_unless_a_wait_is_asked_for`;
  `test_parsers`: `test_kd240_console_board_is_a_linux_board_not_installed`)*
- [ ] KD4 The lathe repo's KD240 flake (cross-repo): `services.mw-posix-node`
  with `localSerial = "/dev/ttyPS1"`, the `serial-getty@ttyPS1` disabled,
  the firewall open for the listen port and UDP 5353, and the `osSlots` /
  `osState` of the `kd240-ab` card. Not done here.
- [ ] KD5 The released SD image (`mw-kd240-aarch64.img.zst`, `nix/kd240-sd.nix`)
  runs unattended on a KD240. Bench record, 2026-12-07, image 26.11.21 from
  the `main-latest` release, console cable only (no HDMI, no known address
  on the LAN):
  - It boots and serves: `mw-posix-node` answers `sys/info` on the console
    (ttyPS1, 115200) about 33 s after U-Boot starts the kernel, ABI v10,
    `board: ZynqMP KD240 revA/B/1`, unclaimed. An installed payload is
    there again after a reset and is started.
  - It reset itself at least once: the next boot's first-stage loader
    printed `XFSBL_ERROR_SYSTEM_WDT_RESET`. `RuntimeWatchdogSec = "30s"`
    is set, so systemd is meant to feed the SoC watchdog; why it expired is
    not known. A later 7-minute watch saw no reset.
  - Later it went fully silent for more than 10 minutes: no node, no
    U-Boot prompt, no reset. The operator reset it by hand and it came up
    as above. Not explained either.
  - A request that arrives during U-Boot's countdown stops the boot at
    the prompt (JC16 names it and `just provision boot` resumes it). The
    image cannot prevent that: the countdown is U-Boot's, in QSPI, before
    `boot.scr` runs.
  The image keeps the journal on the card (`Storage=persistent`, synced
  every second), so the next such event leaves the previous boot's kernel
  log in `/var/log/journal` of partition 2 (`journalctl -k -b -1`, card in
  a reader). Not yet run on the board.
  - 2026-12-08: "silent" again, and it was not hung: it sat at the U-Boot
    prompt (`ZynqMP>`) with ten `sys/info` requests typed on its command
    line. U-Boot's `reset_reason` was `SOFT` (a software reset or a kernel
    panic under `kernel.panic=10`; not the watchdog this time), and a
    probe's bytes stopped the 2 s countdown (`bootdelay=2`, QSPI). The
    earlier "no U-Boot prompt" hang is most likely the same: U-Boot echoes
    nothing until a carriage return, and the probes send none. Typing
    `boot` brought it up with its payload running. `just provision` had
    reported it silent and skipped it; every probe of a KD240 console now
    listens first and writes nothing while the console prints a boot, and
    boots a console it finds at the prompt and waits for Linux
    (`tests/hil/test_discover.py`:
    `test_a_kd240_stopped_at_uboot_is_booted_and_waited_for`,
    `test_a_kd240_that_is_booting_is_not_probed_until_its_kernel_starts`,
    `test_a_console_is_settled_unless_it_is_printing_a_boot`).
  - The same day, from about 5 minutes after that boot: `sshd` accepted
    TCP but sent no banner for minutes while the node, already running,
    answered on the console in 10 ms. New processes could not start, which
    points at the root filesystem: it is on the card in a USB reader
    (`usb 0:1`, "Generic Ultra HS-COMBO"). Not confirmed.
  Outstanding: the cause of the watchdog reset and of the hang. Both need
  the kernel's log, which this image puts on `tty0` only
  (`console=tty0`, the UART being the node's link), so a board with no
  display and no known address gives none. Not yet done on this board: a
  mesh identity (`just provision <index>` through an admin server), since
  the servers were not reachable from the bench that day.

### Operator commands (`justfile`, JC…)

The root `justfile` is the operator's surface: six commands over `mwctl`,
`tests/hil` and the scripts. The pure tests below run under
`pytest tests/hil` with no board attached and under `cargo test -p mwctl`
and `cargo test -p mw`. A requirement left open says what is outstanding.

- [ ] JC1 `just --list` shows exactly six recipes: `discover`, `provision`,
  `remote`, `auth`, `push` and `demo`. Every other recipe is private (its
  name starts with `_`, or it is marked `[private]`). The recipes they
  replace are gone with no alias (CHANGELOG.md has the list). Each command
  prints its usage and exits 2 for an argument it does not know.
  *(tests/hil `test_provision`: `test_installers_are_private_recipes`,
  `test_every_install_recipe_exists_in_the_justfile`,
  `test_index_is_an_optional_positional_and_list_is_gone`; `test_discover`:
  `test_discover_usage_error_exits_2`; `test_push`: `test_usage_errors`)*
  Outstanding: no test reads `just --list`, so the count of six is checked
  by eye.
- [x] JC2 `just discover [lan|usb] [seconds]` prints one numbered list of the
  boards: USB boards (sysfs, then each board's `sys/info`), and LAN nodes
  from Zenoh scouting, DNS-SD and `MW_HIL_LAN`. No argument scans both.
  `seconds` is a whole number of at least 1 and may be given alone. The
  order is the index: USB boards first (ttys in name order, then BOOTSEL
  devices), then LAN boards by node id; a board found on both is listed
  once, under USB. `just discover lan` reads USB too and prints only the
  LAN rows, each under the index it has in the whole list. `just discover`,
  `just provision <index>`, `just provision erase <index>` and
  `just push lan <file> <index>` list with `boards.discover` and
  `boards.numbered` and pick with `boards.select`, so a board has one
  index while the same boards are attached. The raw scout and DNS-SD
  tables are not printed (`mwctl scout` and `scripts/mdns-browse.py` print
  them). `just discover usb` with no board builds nothing.
  *(tests/hil `test_discover`: `test_usb_only_never_scans_the_lan`,
  `test_lan_only_never_reads_usb` (the library call; the command reads USB
  to number), `test_both_kinds_list_usb_first_then_the_lan_in_a_stable_order`,
  `test_one_board_on_usb_and_the_lan_is_listed_once_under_usb`,
  `test_unknown_kind_is_refused`,
  `test_a_kind_filter_keeps_each_boards_own_index`,
  `test_the_listing_prints_the_index_select_takes`,
  `test_discover_arguments`,
  `test_discover_usb_with_no_board_builds_nothing`; `test_unprovision`:
  `test_index_is_one_based`, `test_index_out_of_range_is_an_error`,
  `test_listing_numbers_every_board_from_one`; `test_provision`:
  `test_an_index_takes_that_board_only_by_the_shared_numbering`)*
- [ ] JC3 `just provision` installs the current firmware on every board that
  needs it. `just provision <index>` (digits only) installs on that board,
  whether or not it needs it. Arguments that start with `--` go to
  `tests/hil/provision.py` (`--build`, `--all`, `--no-lan`, `--no-mdns`,
  `--env-only`, `--enroll-lan`, `--mwctl`, `--scout-seconds`, a whole
  number); `--list` is gone. Its sub-commands are the rest of the bench
  work:

  | sub-command | what |
  |---|---|
  | `udev` | the udev rules for the RP and ESP boards and the KD240 carrier (sudo) |
  | `wasm [--no-xtensa]` | `scripts/check-wasm-backends.sh` (WM8) |
  | `build <chip> [variant]` | build one chip's firmware; no chip lists them |
  | `erase <index>` | remove one board's pinned key; takes an index or a name, and with neither lists the boards and exits 2 |
  | `os <image> <cert> <version>` | a Linux root onto the KD240 over the LAN (OS7) |
  | `check [pytest args]` | `pytest tests/hil` with the arguments passed through |
  | `image` | the Raspberry Pi SD image; prints its path |
  | `x86 <target> [--reboot]` | the generic x86_64 system onto a machine's USB stick |
  | `flash [index] [--chip <chip>] [--build] [--all] [--dry-run]` | a first firmware through a ROM bootloader or a debug probe (JC15) |
  | `boot [index]` | type `boot` at a KD240 console stopped at its U-Boot prompt (JC16) |

  Any other first argument prints the usage and exits 2. The per-chip
  install steps are the private recipes `_install-<chip>`;
  `tests/hil/boards.py` calls them, an operator does not.
  *(tests/hil `test_provision`: all six tests; `test_unprovision`:
  `test_erase_without_a_target_lists_the_boards_and_exits_2`,
  `test_erase_reports_a_bad_index`,
  `test_name_matches_tty_serial_node_chip_or_id`)* Outstanding: the
  recipe's dispatch on its first argument has no test, and an install is a
  hardware run.
- [x] JC4 `just push lan <file> [index]` sends a file to a board found by
  discovery, USB boards included, on the board's own link. With no index
  and one board it takes that board; with several it lists them and sends
  nothing. `just push remote <file> <node>` sends to node `<node>` (16 hex
  digits) through `MW_ZENOH_ROUTER`, which must be `tls/host:port`, with
  the certificate in `MW_ZENOH_TLS_DIR`. A `.wasm` file goes through
  `mwctl upload --start`, a `.uf2`, `.bin` or `.slot` file through
  `mwctl fw update`; any other file is refused. The request is signed with
  `MW_HIL_PKCS11`, or with `MW_HIL_KEY` when that is unset. Refused before
  anything is sent or built: an unsigned push over Zenoh (`lan` or
  `remote`), a firmware image for a board reached over UDP, and a board in
  BOOTSEL. *(tests/hil `test_push`:
  `test_a_wasm_file_is_a_payload_and_an_image_is_firmware`,
  `test_payload_argv_is_upload_start_and_firmware_argv_is_fw_update`,
  `test_lan_argv_goes_directly_to_the_board`,
  `test_lan_refuses_what_mwctl_would_refuse_later`,
  `test_remote_argv_goes_through_the_router_over_mtls`,
  `test_no_index_uses_the_only_board_and_lists_several`,
  `test_remote_needs_the_router_and_the_tls_directory`,
  `test_usage_errors`)* The tests pin the argument vectors; a push to a
  board is a hardware run.
- [ ] JC5 `just auth [login|status|token|logout]` runs `mwctl auth` with
  that verb against `MW_AUTH_ISSUER` (JC6); no argument is `login`, and any
  other argument prints the usage and exits 2. Outstanding: the recipe has
  no test; `mwctl auth` itself is covered by mwctl's `auth` tests and the
  demo (`just demo`).
- [x] JC6 **No default server.** The four variables that name a remote
  server (`MW_AUTH_ISSUER`, `MW_ADMIN_URL`, `MW_ZENOH_ROUTER`,
  `MW_ZENOH_TLS_DIR`) have no built-in value. Each is taken from the
  process environment (an empty value counts as unset), else from
  `remote.env` (JC7), else it is unset. A command that needs an unset one
  stops before it contacts anything, with a message that names the
  variable and `just remote`: `MW_ZENOH_ROUTER is not set: export it, or
  store it with: just remote router <tls/host:port>`. *(tests/hil
  `test_remote`: `test_environment_wins_over_the_file_and_unset_is_named`,
  `test_unset_is_an_error_naming_the_variable_and_just_remote`;
  `test_push`: `test_remote_needs_the_router_and_the_tls_directory`;
  `test_provision`:
  `test_the_mesh_identity_reads_the_router_from_remote_env`)*
- [x] JC7 `just remote [auth <issuer-url>] [admin <url>] [router
  <tls/host:port>] [tls <dir>] [clear]` writes
  `$XDG_CONFIG_HOME/mwctl/remote.env`, else `~/.config/mwctl/remote.env`,
  beside `auth.json`: mode 0600, in a directory made 0700, replaced
  atomically. A call sets the values it names and keeps the others;
  `clear` removes the stored values (alone it removes the file, with new
  values it keeps only those). A value is checked before anything is
  stored: the two URLs are `https://<host>`, or plain `http` to localhost
  or 127.0.0.1 only, with no `user@`; the router is `tls/host:port`; the
  TLS directory exists and is stored as an absolute path; an empty value
  is refused. With no argument it prints each of the four variables, its
  value in effect and its origin (the environment, the file, or unset).
  Readers take only lines of the form `NAME=value` whose name is one of the
  four; every other line is ignored, no value is expanded or unquoted, and
  the file is never sourced. A recipe that needs a value in a shell gets
  quoted `export` lines, so a value cannot run a command. *(tests/hil
  `test_remote`: `test_the_file_sits_beside_auth_json`,
  `test_only_the_four_names_are_read_and_nothing_is_evaluated`,
  `test_exports_are_quoted_so_a_shell_never_evaluates_a_value`,
  `test_the_file_is_written_0600_in_a_0700_directory`,
  `test_values_are_validated_before_they_are_stored`,
  `test_set_show_and_clear_round_trip`,
  `test_a_bad_value_stores_nothing_and_an_unknown_word_is_a_usage_error`)*
- [x] JC8 `tools/mw` names no server by default. `MW_LAB_NODES` has no
  default; `mw load` and `mw robot enroll` need it and fail at plan time,
  exit status 2, with `mw: MW_LAB_NODES is not set: set it to the
  comma-separated node addresses, server first`. `mw robot enroll` also
  needs `MW_GATEWAY_SNI` and `MW_ZENOH_SNI`, each a host name, and writes
  them to `robot.env` (MS62). Unset, empty and blank are the same. Every
  other command plans without any of them.
  *(`cargo test -p mw`: `tools/mw/src/env.rs`: `no_server_is_a_default`; `tools/mw/src/plan.rs`:
  `no_server_is_built_in`; `tools/mw/src/robot.rs`:
  `ms62_files_follow_the_robot_dir_contract`; `tools/mw/tests/dry_run.rs`:
  `ms64_usage_and_plan_errors_exit_2`)*
- [ ] JC9 Defaults that stay, because they are not servers of ours:
  loopback endpoints of a daemon on the same host (`tcp/127.0.0.1:...` in
  `updates/`, `robot/` and `nix/posix-node.nix`); in-cluster service names
  rendered into manifests, which name a peer inside the cluster the
  manifest is applied to; the web page deriving `wss://updates.<site>`
  from the host name it was served from; and example hosts in help text
  and tests, which nothing connects to. No other default names a host.
  Outstanding: no script searches the sources for one; the list was made by
  reading them.
- [x] JC10 Default waits of a request and of a scan.

  | what | was | is |
  |---|---|---|
  | scan window: `mwctl scout`, `just discover`, `mdns-browse.py --seconds`, `provision.py --scout-seconds`, pytest `--mw-scout-seconds` | 3 s | 1 s |
  | scout settle, connect timeout, query wait | 500 ms, 2000 ms, 2 s | 50 ms, 50 ms, 500 ms |
  | worst-case default scan | about 12 s | 2.6 s |
  | `mwctl --timeout` over serial and UDP; HIL `Mwctl.timeout_ms` | 1000 ms, 1500 ms | 300 ms |
  | one Zenoh query | 8 s for every key | 2 s, with the floors below |
  | first `sys/info` over Zenoh | 30 s | asked again for 5 s |
  | KD240 console in discovery | a 45 s wait | one 300 ms probe; `MW_HIL_KD240_WAIT_S` restores a wait |

  A request the board answers only after some work has a floor, one
  classification for every link (`link::pace`). A longer `--timeout` wins;
  a shorter one does not shorten a floor.

  | class | keys | serial and UDP | Zenoh |
  |---|---|---|---|
  | settle | `sys/payload/start`, bind, `sys/net/addr`, fw abort, fw reboot, `sys/peer/*` | 1 s | 1 s |
  | settle | fw chunk | 1 s | 8 s |
  | erase | loader begin and commit, trust claim, fw begin and confirm | 5 s | 8 s |
  | hash | fw commit | 15 s | 8 s |
  | root | every `sys/os/*` request except info | (not served) | 8 s |

  *(mwctl:
  `link::tests::the_default_request_timeout_is_300_ms_and_the_floors_stay`,
  `timeouts_extend_the_requests_that_erase`;
  `zlink::tests::ordinary_queries_wait_2_s_and_the_erasing_ones_8_s`,
  `an_explicit_timeout_sets_ordinary_queries_and_never_shortens_a_floor`,
  `the_first_sys_info_waits_5_s_unless_a_longer_timeout_is_given`;
  `scout::tests::h4_a_default_scan_ends_within_five_seconds`;
  `cli::tests::h4_scout_needs_no_link_and_takes_only_seconds`,
  `the_default_timeout_is_300_ms_on_a_port_and_over_udp`;
  tests/hil `test_discover`:
  `test_kd240_console_gets_one_short_probe_unless_a_wait_is_asked_for`,
  `test_provision`: `test_index_is_an_optional_positional_and_list_is_gone`)*
- [x] JC11 `--timeout` on a `--zenoh` or `--zenoh-listen` route sets the
  timeout of a query on an ordinary key (it was ignored there); not given,
  Zenoh's 2 s applies, not the serial 300 ms. It never shortens the 5 s
  wait for the first `sys/info` and lengthens it only above 5000 ms. It is
  not taken with `--espnow`, which has its own timing. `MW_USB_TIMEOUT_MS`
  (a serial port) and `MW_NET_TIMEOUT_MS` (UDP and Zenoh) set the request
  timeout the recipes and `tests/hil` pass to `mwctl` as `--timeout`, 300
  by default on every route, so a Zenoh query from the recipes waits
  300 ms or its floor. On a zenoh-listen route, where the board connects
  to the host, they pass none. A value that is not a whole number of at
  least 1 is an error that names the variable. *(mwctl:
  `cli::tests::timeout_is_kept_for_a_zenoh_route_only_when_given`,
  `zlink::tests::an_explicit_timeout_sets_ordinary_queries_and_never_shortens_a_floor`,
  `the_first_sys_info_waits_5_s_unless_a_longer_timeout_is_given`;
  tests/hil `test_discover`:
  `test_timeouts_default_to_300_ms_and_follow_the_environment`; `test_push`:
  `test_lan_argv_goes_directly_to_the_board`,
  `test_remote_argv_goes_through_the_router_over_mtls`)*
- [ ] JC12 Waits on a person or a reboot. The BOOTSEL wait (a person
  holding a button) is 30 s, was 120 s; `MW_HIL_BOOTSEL_WAIT_S` (seconds)
  overrides it, and `BOOTSEL_WAIT` is read when that is unset. Not
  shortened: the wait for a board to come back after an install or an
  erase (`boards.reattach`, `unprovision.SETTLE_SECONDS`), `os update`,
  and the ceilings on subprocesses. A board that takes its usual time to
  reboot after `just provision` is still reported as installed.
  *(tests/hil `test_unprovision`:
  `test_the_wait_is_bounded_by_settle_seconds`,
  `test_a_board_that_answers_after_a_moment_is_success`)* Outstanding: the
  BOOTSEL wait is in the `_install-rp2350` recipe with no test, and the
  reattach after an install needs a board.
- [x] JC13 The scan a recipe asks for is the scan that runs. `mwctl scout`
  takes a whole number of seconds; the recipes pass one (a fraction is
  rounded up), and a scout that exits non-zero is reported on stderr with
  its message: the boards the other sources found are still listed and
  `just discover` exits 1. (Provisioning passed `--seconds 1.0`, mwctl
  refused it, and the unchecked exit meant boards reachable only by
  scouting were never found.) One `mwctl` serves every recipe: it is built
  when first needed, once, with the features `zenoh,auth`, so a second
  command links nothing; `MWCTL` names a binary to use instead. (The
  device listing built it twice with different features and relinked on
  every run.) *(tests/hil `test_discover`:
  `test_scout_seconds_reach_mwctl_as_a_whole_number`,
  `test_scout_exit_status_is_checked_and_stderr_surfaced`,
  `test_a_failing_scout_is_reported_and_the_rest_is_still_found`,
  `test_one_mwctl_build_covers_scout_tls_and_auth`)*
- [ ] JC14 The robot module names no server. In `nix/robot.nix`
  `services.mw-robot.environmentDefaults` defaults to `{ }`, and the six
  server settings (`MW_SPIRE_SERVER_ADDRESS`, `MW_GATEWAY_ADDRESS`,
  `MW_GATEWAY_PORT`, `MW_GATEWAY_SNI`, `MW_ZENOH_GATEWAY_PORT`,
  `MW_ZENOH_SNI`) have no default. A system sets all six there, or sets
  `services.mw-robot.serverFromEnvFile` (default false) and leaves the
  rest to `robot.env`; one that does neither fails an assertion that names
  the missing settings. The robot VM (`nix/robot-vm.nix`) and the Pi image
  (`nix/robot-pi.nix`) set `serverFromEnvFile`, so `robot.env` is required
  on them. At run time `spire-agent` and `mw-envoy` start through a check:
  a setting still unset stops the unit with exit status 78 and the line
  `<unit>: <VAR> is not set: set it in /var/lib/mw-robot/robot.env ...`,
  and the unit is not restarted. When an Envoy setting is left to
  `robot.env`, `mw-envoy` has `ConditionPathExists` on that file, so an
  unprovisioned image boots with Envoy held back and nothing failed
  (MS44). *(`checks.robot-boots`, subtests "unprovisioned robot boots: the
  app up, envoy and the agent held back, nothing failed" and "a robot.env
  that leaves a server setting out stops the unit, naming it")*
  Outstanding: the check is a VM test and has not been recorded as run
  since the change, and no check evaluates a system that sets neither
  option to see the assertion.
- [ ] JC15 `just provision flash` gives a board its first firmware through
  whatever USB shows of it, with nothing of ours on the board: no
  bootloader, no running firmware, and never `mwctl fw update`. It reads
  USB only (`boards.discover` with `usb`), so its index is the one
  `just discover` prints, and under each device it prints the path it
  would take or why there is none (`tests/hil/flash.py`, `plan`):

  | USB device | path (`boards.bootstrap_command`) |
  |---|---|
  | Pico, Pico 2 in BOOTSEL (`2e8a:0003`, `2e8a:000f`); rp-base (`2e8a:0009`) | picotool; the Pico 2 gets the factory image |
  | ESP USB-JTAG, UART bridges | the ESP ROM (espflash, esptool); a silent one is asked which chip it is |
  | STM32 ROM DFU (`0483:df11`) | dfu-util, alternate setting 0 only (NF5); the BTT EBB42 |
  | micro:bit v2 DAPLink (`0d28:0204`) | probe-rs over SWD |
  | the EVKB's J-Link (`1366:0105`) | SWD: the bootloader at 0x0 and slot A, read back (`_flash-rt1050`); nothing else is erased |
  | ST-Link, any other J-Link, Raspberry Pi Debug Probe | probe-rs over SWD to the chip `--chip` names (`nrf52833`, `stm32g0b1`) |

  The ROM's DFU device and the probes are USB rows of `just discover`
  too (after the ttys, as BOOTSEL devices are; a probe with a serial port
  is listed at that port). A probe's debug port is driven only by a
  flash, never by discovery. With no index, every device with a path that
  does not already answer on this ABI is flashed; a probe whose target is
  not named is listed and left alone, and so is a Linux board; an index
  flashes that device whatever it runs, and is refused when it has no
  path. `--chip` needs an index and cannot name a chip the device's USB id
  rules out. `--dry-run` flashes nothing. Plain `just provision` skips an
  unnamed probe and installs through the ROM's DFU.
  *(tests/hil `test_flash`: all ten tests)* Outstanding: no path was run
  on a board for this change (none was attached); the EVKB path over SWD
  and the probe paths to a chip named by `--chip` are new and unproven,
  the others run recipes that were already used.
- [x] JC16 The bench work is three steps and each command says which is
  next. `just` with no argument prints them before the recipe list:
  `just discover`, `just provision [index]`, `just push lan <file> [index]`
  (`boards.STEPS`). Under each board `just discover` prints one command to
  run as printed, index filled in, from what the board said
  (`boards.next_step`): `just provision flash <i>` for a board in its ROM
  bootloader (with `--chip <chip>` for a debug probe), `just provision <i>`
  for one that is silent or on another ABI, `just discover` again for a
  KD240 console that does not answer yet, `just push lan hello <i>` for a
  current board with no payload, and `ready:` with the replace command
  once it has one. A board that runs payloads is asked `trust info`, so
  the line says whether an unsigned payload is accepted or which variable
  to set first; a Linux board on USB gets a second line, `mesh:`, for its
  identity, naming `just remote router` when no router is set. `just
  provision` prints the same lines after an install and when nothing
  needs one, and `just push` ends with `next: just discover`. `hello` in
  place of a file is the built-in test payload (`boards.hil_payload`), so
  the third step needs no build. A KD240 console that does not answer is
  sent one carriage return, and when U-Boot's prompt comes back the line
  is `just provision boot <i>`, which types `boot` there and nothing
  anywhere else: any byte that reaches the console during U-Boot's
  countdown stops autoboot, a probe's request included, and the board
  then stays silent until someone resumes it (`boards.at_uboot_prompt`,
  `uboot_boot`, `boot_main`).
  *(tests: `test_discover.py` `test_next_step_follows_the_boards_state`,
  `test_a_silent_kd240_at_the_uboot_prompt_is_told_to_boot`,
  `test_the_prompt_is_recognised_and_boot_is_typed_only_at_it`,
  `test_provision_boot_resumes_only_a_silent_kd240_console`,
  `test_a_linux_board_on_usb_is_also_told_its_mesh_step`,
  `test_the_listing_puts_each_boards_next_step_under_it`,
  `test_only_a_current_payload_board_is_asked_for_its_trust`,
  `test_the_three_steps_name_the_three_commands`; `test_push.py`
  `test_hello_is_the_built_in_payload_and_a_success_names_the_next_step`.
  Run on a KD240 over its console's USB cable, 2026-12-07: discover named
  the push, `just push lan hello 1` installed and started the payload, and
  discover then printed `ready: payload running`.)*

### DMA routes (ABI 4)

Frame streams between devices without copying through guest memory. A
payload configures a *route* and the host runs it: a **source route**
captures frames (a camera, or the synthetic test pattern standing in for
one) into host-owned DMA-capable buffers and publishes each frame on a key
as chunks; a **sink route** subscribes a key and DMAs the chunks to an SPI
bus opened with `spi_open`, sending a per-frame preamble (e.g. the
`CASET`/`RASET`/`RAMWR` window, D/C low for command bytes and high for
their parameters) before each frame's first chunk and the pixel data with
D/C high. Pixels are RGB565 big-endian (display-ready), default 120×120
(28 800 bytes). Over ESP-NOW a message carries at most 179 bytes whatever
the key, so a chunk is a 12-byte header and up to 166 data bytes (174
chunks per 120×120 frame). The contract is `wasm_abi::route` (imports,
config layouts) and `stream` (chunk wire format, chunker, sink rules,
test pattern), both pure, `no_std` and heap-free. A source may instead
stream baseline JPEG (the OV2640's native output, decoded by the receiving
payload): each frame is one JPEG of varying length (R14).

- [x] R1 ABI 4 is a superset of ABI 3: `route_source` (5 params),
  `route_sink` (5), `route_stop` (1) and `route_stat` (2) are appended to
  `wasm_abi::IMPORTS`, `ABI_VERSION` is 4, and ABI 1–3 modules still load
  because imports are checked by name and signature only —
  `wasm_abi::tests::revisions_are_prefixes_of_the_import_table`;
  `wasm-host/tests/abi4.rs` `r1_every_import_links_and_older_revisions_still_load`;
  `abi-check` `tests/payloads.rs` `abi3_examples_import_no_abi4_functions`.
- [x] R2 The chunk wire format is a 12-byte header (version, first/last
  flags, `u16` frame sequence, `u32` byte offset, `u32` frame length, all
  little-endian) followed by at least one data byte lying inside the frame;
  truncated, unknown-version, inconsistent-flag, empty and out-of-frame
  chunks are refused; a chunk of 166 data bytes fits one ESP-NOW message —
  `stream::chunk::tests::*` (`layout_and_round_trip`,
  `rejects_truncated_version_and_flags`,
  `rejects_zero_length_and_out_of_frame_data`, `write_needs_room`,
  `seq_is_little_endian_and_full_range`); `stream::tests::espnow_budget`;
  compile-time assertion against `espnow::MAX_PAYLOAD` with `espnow`.
- [x] R3 The source chunker splits a frame of `1..=MAX_FRAME_BYTES` bytes
  into chunks of `1..=MAX_CHUNK_DATA` bytes, any chunk computable directly
  from its index, and its output round trips through a sink into the
  original frame —
  `stream::source::tests::*` (`splits_into_full_chunks_and_a_short_tail`,
  `exact_multiple_and_single_chunk`, `rejects_bad_sizes`, `seq_wraps`,
  `chunker_output_feeds_a_sink_end_to_end`).
- [x] R4 The sink state machine (state in, `Step` out) forwards a chunk only
  when it is a new frame's first chunk (preamble first) or the exact
  continuation of the frame in progress, so loss, reordering, duplicates,
  sequence wrap, wrong frame sizes, zero-length and overrunning chunks never
  put a byte in the wrong place —
  `stream::sink::tests::*` (`in_order_frame_completes`, `single_chunk_frames`,
  `loss_of_a_middle_chunk_abandons_the_frame`,
  `loss_of_the_first_chunk_skips_the_frame`,
  `loss_of_the_last_chunk_is_abandoned_by_the_next_frame`,
  `duplicates_are_dropped_without_disturbing_the_frame`,
  `reordering_never_forwards_a_misplaced_chunk`,
  `exhaustive_small_permutations_never_misplace`, `seq_wrap_is_a_new_frame`,
  `wrong_size_frames_are_dropped`,
  `malformed_zero_length_and_oversize_chunks_are_dropped`,
  `receive_returns_the_data_to_send`,
  `source_restart_with_the_same_seq_loses_one_frame`);
  `stream::tests::stats_count_steps_and_saturate`, `source_stats`.
- [x] R5 The fake camera is a deterministic RGB565 big-endian test pattern
  (frame-number band, moving bar, shifting gradient) that differs every
  frame and can be generated for any byte range, so a host fills one chunk
  at a time without a frame buffer — `stream::pattern::tests::*`.
- [x] R6 Route arguments are validated in one place: source kind, source
  config (exactly 10 bytes: width and height `1..=320`, RGB565 or JPEG (R14), flags 0,
  period ≥ 10 ms, chunk size `1..=500` or 0 for 166, frame ≤ 153 600
  bytes), sink config (D/C pin, flags 0, frame length, up to 8 preamble
  segments of D/C level and bytes, at most 64 bytes, nothing trailing), the
  MIPI-DCS window helper, stat selectors and handles `0..4` —
  `wasm_abi::route::tests::*`.
- [x] R7 Routes report through `on_irq` with `RouteFrames` (5),
  `RouteDropped` (6) and `RouteStopped` (7) events; frame counts coalesce
  per route so a stream occupies one queue slot —
  `wasm_abi::events::tests::route_events_coalesce_per_handle_and_stops_do_not`.
- [x] R8 `wasm-host` implements the route imports through `Device` methods
  defaulting to `Unsupported`, checks source kind or bus and config length
  before pointers, never passes bad arguments to the device, maps a device
  handle outside `0..4` to `NoResources`, saturates counters at `i32::MAX`
  and dispatches route events to `on_irq` —
  `abi::tests::route_source_checks_arguments_before_pointers`,
  `route_sink_checks_arguments_before_pointers`; `wasm-host/tests/abi4.rs`
  (`r8_*`).
- [x] R9 The payload SDK exposes routes safely (`route::Route::source`,
  `Route::sink`, `stat`, `stop`, `on_event`; `irq::Event::RouteFrames`,
  `RouteDropped`, `RouteStopped`) with no new `unsafe` (the route imports
  only read guest memory), and `abi-check` treats `route_source` and
  `route_sink` as event sources that require `on_irq` —
  `mw-payload` `route::tests::*`, `irq::tests::decodes_route_events`;
  `abi-check` `tests::route_starters_require_on_irq_and_stop_stat_do_not`.
- [ ] R10 The desktop and browser simulators run source and sink routes
  (test pattern source; a sink that records or renders the frames), so the
  camera and display payloads run without hardware.
  - [x] Desktop (`payload-sim`): a test-pattern source route publishes each
    frame on the simulator clock (real and `--virtual`) as `Chunker`
    chunks filled by `stream::pattern`, the camera is `Unsupported`, and
    late clocks count skipped frames; a sink route on an open SPI bus owns
    the bus and D/C pin, steps a `stream::Sink`, sends the preamble and
    forwarded data to a GC9A01-like 240×240 panel model (`CASET`, `RASET`,
    `RAMWR`, RGB565 big-endian), raises `RouteFrames` / `RouteDropped`,
    and keeps `route_stat` counts; `--peer` runs two payloads over a
    shared in-memory bus, `--loss`/`--seed` drop messages reproducibly,
    and `--dump-panel` writes the panel as PPM. Lossy delivery never
    writes a pixel outside the window or one that belongs to no frame —
    `tools/payload-sim/tests/r10.rs`
    (`r10_camera_and_display_payloads_stream_the_pattern_onto_the_panel`,
    `r10_lossy_bus_never_draws_misplaced_pixels`,
    `r10_real_time_routes_follow_the_wall_clock`); `sim::tests::*`
    (`r10_source_chunks_drive_the_sink_onto_the_panel`,
    `r10_lossy_delivery_never_misplaces_pixels`,
    `r10_late_clock_skips_source_frames`); `sim::route::tests::*`,
    `sim::panel::tests::*`, `sim::bus::tests::*`.
  - [ ] Browser (`web/protocol-wasm`): not yet; its device still answers
    the route imports with `Unsupported`.
- [ ] R11 ESP32-CAM firmware: a test-pattern source route publishes
  120×120 frames on `app/cam/frame` over ESP-NOW from DMA-capable buffers;
  later the OV2640 behind the same `SourceKind::Camera`.
  - [x] ESP-NOW in the ESP base firmware (feature `espnow`, ESP32 and
    ESP32-S3; esp-radio 1.0.0-beta.1, ported from the conagotchi badge):
    the Wi-Fi station sits on fixed channel 1 and the middleware
    `EspNowTransport` filters `Prefix("app")`; payload publishes on
    `app/...` keys are broadcast, received `app/...` samples are delivered
    to subscriptions or sink routes, and both queues drop and count when
    full — `esp_base::radio::tests::*`
    (`r11_r12_only_app_keys_go_over_the_air`,
    `r11_r12_counters_saturate_and_report_on_new_losses`).
  - [x] Source route core: the first frame is due at start and each next
    one a period later; chunks go back to back, each broadcast awaited to
    its send callback (one frame queued in the driver at a time); a late
    frame starts at once and whole missed periods are skipped as dropped
    frames (only the latest is generated); a failed broadcast abandons the
    frame; each chunk's ESP-NOW frame (radio header, key, chunk header,
    pattern bytes generated in place, no frame buffer) decodes back to the
    pattern; routes take turns; results of stopped or restarted routes are
    ignored; chunks over 167 bytes, non-`app` keys and `Camera` are
    `Unsupported` — `esp_base::route::source::tests::*`
    (`r11_first_frame_is_due_at_start_then_every_period`,
    `r11_chunks_follow_back_to_back_within_a_frame`,
    `r11_a_late_frame_starts_at_once_and_whole_missed_periods_are_dropped`,
    `r11_a_failed_broadcast_abandons_the_frame`,
    `r11_clock_wrap_and_large_chunks`,
    `r11_write_frame_builds_a_radio_frame_with_the_pattern_in_place`,
    `r11_written_frames_rebuild_the_pattern_through_a_sink`,
    `r11_write_frame_refuses_what_does_not_fit`);
    `route::sources::tests::*` (`r11_idle_wait_and_send`,
    `r11_routes_take_turns`,
    `r11_stopped_or_restarted_routes_ignore_late_results`);
    `route::tests::r11_r12_reports_become_route_events`.
  - [ ] On the ESP32-CAM: `cam_stream` streams the pattern over the air
    (`./build.sh esp32` builds; not yet run on hardware); the OV2640
    behind `SourceKind::Camera`.
- [ ] R12 Conagotchi badge firmware (ESP32-S3, GC9A01 on SPI2: SCK 12,
  MOSI 11, CS 10, DC 13, RST 14): a sink route DMAs received chunks to the
  panel with the preamble re-sent at each frame start; the payload
  initialises the panel over `spi_open`/`spi_transfer`/GPIO.
  - [x] Sink route core: a frame start sends every preamble segment with
    D/C at its level and then the data with D/C high, a continuation sends
    data only, dropped chunks send nothing and gaps abandon the frame, at
    most `MAX_TRANSFERS` transfers per chunk; one sink per bus, D/C pin
    and key, handles `0..4` (`NoResources` when full, `Busy` for a handle
    not running) — `esp_base::route::sink::tests::*`
    (`r12_frame_start_sends_the_preamble_with_dc_levels_then_data`,
    `r12_dropped_chunks_make_no_transfer_and_gaps_abandon_the_frame`,
    `r12_no_preamble_means_data_only_and_transfers_are_bounded`);
    `route::table::tests::*` (`r11_r12_handles_are_allocated_and_freed`,
    `r12_a_sink_owns_its_bus_pin_and_key`,
    `r12_sink_state_is_stored_and_long_keys_are_refused`).
  - [ ] On the badge (`./build.sh esp32s3` builds; not yet run on
    hardware): chunks received over ESP-NOW or serial on the sink's key
    skip `on_message` and are DMAed from the received buffer to SPI2
    (`SpiBus::write_route`, no `DmaDone`); while the route runs
    `spi_open`/`spi_transfer` on bus 0 and GPIO calls on the D/C pin are
    `Busy` (a D/C pin the payload drives as an output is taken over);
    `route_sink` is `Busy` while a payload transfer is in flight; a failed
    transfer releases bus and pin and raises `RouteStopped`.
  - [x] Stopping a payload in any state (bus idle, payload transfer in
    flight, sink-route write mid-frame) cancels what runs and returns SPI2
    and its static DMA buffers to the hardware home, so the next payload
    (same boot) can `spi_open` again; starting while a transfer runs is
    `Busy` and keeps that transfer; a transfer that fails to start hands
    the parts back. The driver and buffers are always either idle or inside
    the running transfer (`esp_base::periph::dma_hw::DmaHw`) —
    `periph::dma_hw::tests::*` (`r12_stop_while_idle_returns_the_parts`,
    `r12_stop_during_a_payload_transfer_cancels_and_returns_the_parts`,
    `r12_stop_during_a_route_write_cancels_and_returns_the_parts`,
    `r12_starting_while_in_flight_is_busy_and_keeps_the_transfer`,
    `r12_a_transfer_that_fails_to_start_hands_the_parts_back`,
    `r12_parts_survive_any_number_of_payload_runs`).
- [ ] R13 Camera and display payloads (Rust SDK) and an end-to-end run
  between the two devices.
  - [x] `payloads/examples/cam_stream` (ESP32-CAM): a `TestPattern`
    source route on `app/cam/frame`, 120×120 RGB565 every 200 ms in
    166-byte chunks (174 ESP-NOW messages a frame, 870 a second, within a
    1000-a-second budget); route events counted and published on
    `app/cam/stats` (three `u32` LE); a stopped route restarted at once,
    else on every tick; `SourceKind::Camera` is a one-constant change —
    `cam_stream` `tests::*` (`config_bytes_match_the_abi_example`,
    `a_frame_is_174_espnow_messages_within_budget`,
    `source_is_the_test_pattern_until_the_camera_lands`,
    `events_accumulate_and_a_stop_asks_for_a_restart`, `counters_saturate`,
    `stats_encoding_is_three_le_words`, `host_stub_start_fails_cleanly`).
  - [x] `payloads/examples/cam_view` (conagotchi badge): opens SPI2 at
    40 MHz and the D/C and reset pins, runs the `mipidsi` 0.10 GC9A01 init
    sequence with the badge's inversion-on and BGR options (each command
    with D/C low, its parameters with D/C high, one transfer per
    `DmaDone`, delays on a one-shot timer), clears the panel black in 30
    padded transfers, then starts a sink route with D/C 13, 28 800-byte
    frames and `Preamble::mipi_window(60, 60, 179, 179)`; a failed step or
    a stopped route backs off 1 s and repeats the bring-up, giving up after
    5 failures in a row. The decisions are pure state machines
    (`Sequencer`, `Controller`) —
    `cam_view` `tests::*` (`init_sequence_matches_mipidsi_gc9a01_with_the_badge_options`,
    `reset_then_power_up_delay_come_first`,
    `sleep_out_waits_120_ms_before_display_on`,
    `clear_fills_the_whole_panel_in_bounded_transfers_after_ramwr`,
    `sequencer_ignores_unawaited_events_and_fails_on_dma_errors`,
    `sink_config_bytes_match_the_abi_example`,
    `controller_boots_reopens_and_starts_the_sink`,
    `route_stop_backs_off_then_redoes_the_bring_up`,
    `repeated_failures_give_up`, `a_started_route_resets_the_failure_count`,
    `stats_accumulate_and_saturate`,
    `host_stub_bring_up_backs_off_instead_of_panicking`).
  - [x] Both validate against the ABI and `cam_view` fits the badge
    (1-byte pages, 16 KiB memory, 4 KiB stack, 13 154-byte image,
    reproducible) — `abi-check` `tests/payloads.rs` (`rust_cam_stream_example`,
    `rust_cam_view_example`, `cam_view_fits_the_badge`,
    `p5_forbid_unsafe_code_examples_export_the_abi`);
    `scripts/check-all.sh`.
  - [ ] End-to-end run between the ESP32-CAM and the badge (needs R11 and
    R12). In `payload-sim` (`--peer`, `--virtual`, 50 000 fuel, 16 KiB
    memory) the pair brings the panel up in 330 ms and draws every frame
    in the centre window; the most fuel any call needed was 27 971
    (`cam_view`'s `init`) and 6 637 for `cam_stream`.
- [ ] R14 The camera stream is baseline JPEG: a source config may say
  `PixelFormat::Jpeg`; until the OV2640 driver lands, the fake camera
  serves baked JPEG frames, and the badge decodes them in WASM.
  - [x] ABI: format byte 1 is JPEG; width and height (`1..=320`) describe
    the image, the period and chunk rules are those of RGB565, and the
    frame length varies per frame (each chunk header's `total`,
    `1..=MAX_FRAME_BYTES`), so `SourceConfig::fixed_frame_len` is `None`;
    a 240×240 JPEG source at 200 ms encodes as `[240, 0, 240, 0, 1, 0,
    200, 0, 166, 0]`; the host accepts it —
    `wasm_abi::route::tests::jpeg_source_config`,
    `source_kinds_and_formats`, `source_config_rules`;
    `wasm-host` `abi::tests::route_source_checks_arguments_before_pointers`.
  - [x] Fixtures: 8 frames of a moving scene (gradient shifting per frame,
    a bar crossing the image once per loop, the frame number as a
    seven-segment digit and as bits in a counter band) at 240×240 and
    120×120 in `fixtures/cam/jpeg<size>/frame_<nn>.jpg`, baseline JPEG
    YCbCr 4:2:0, quality 60, no restart markers, no APPn, 4.1–4.7 KB (25–29
    chunks of 166 bytes) at 240×240 and 2.1–2.4 KB at 120×120. They are
    produced by an integer-only encoder (`tools/jpeg-fixtures`), and a
    fresh run reproduces the committed bytes exactly —
    `jpeg-fixtures` `tests/fixtures.rs`
    (`committed_fixtures_match_a_fresh_run`,
    `generation_is_deterministic_and_frames_differ`); `encoder::tests::*`
    (`zigzag_starts_and_ends_right_and_is_a_permutation`,
    `huffman_tables_are_complete_and_cover_every_symbol`,
    `fdct_matches_the_reference_dct`,
    `quantize_rounds_half_away_from_zero_and_tables_scale`,
    `categories_and_magnitudes`, `bit_writer_stuffs_and_pads`,
    `writes_a_baseline_420_stream`); `scene::tests::*`;
    `stream::frames::fixtures::tests::*`
    (`frames_are_baseline_420_jpegs_of_their_size`,
    `sizes_and_chunk_counts`, feature `cam-fixtures`).
  - [x] Fake JPEG camera core (`stream::frames`, `no_std`, no heap): a
    `FrameSet` of stored frames is checked once (non-empty, each
    `1..=MAX_FRAME_BYTES`) and loops (frame `i` is `frames[i % n]`); a
    `FrameSource` (pattern or set) gives each frame's length, its
    `Chunker` and any byte range written into a caller's buffer, so the
    chunks of every frame rebuild it with its own `total`; for
    `TestPattern`, RGB565 serves the pattern and JPEG the fixture set of
    that size (`InvalidArgument` for another size, `Unsupported` without
    `cam-fixtures`) — `stream::frames::tests::*`
    (`sets_are_checked_once`, `frames_loop_and_vary_in_length`,
    `fill_copies_any_range_and_stops_at_the_end`,
    `pattern_source_matches_the_pattern`,
    `chunks_rebuild_each_stored_frame`,
    `test_pattern_picks_the_source_by_format`).
  - [x] `payload-sim`: a JPEG `TestPattern` source publishes the fixture
    frames in order, looping, one per period, every chunk carrying its
    frame's length; other JPEG sizes are `InvalidArgument` —
    `sim::route::tests::jpeg_chunks_are_the_fixture_frames_in_order`;
    `sim::tests::r10_jpeg_source_publishes_the_fixture_frames_in_order`.
  - [x] ESP base firmware (ESP32, ESP32-S3; feature `cam-fixtures`): each
    frame gets its own chunker, frames vary in length and loop, skipped
    periods jump through the loop, and each chunk is copied from the
    flash-resident frame straight into the ESP-NOW frame buffer (no frame
    buffer); a chunk past the stored frame is refused; JPEG without the
    feature is `Unsupported` — `esp_base::route::source::tests::*`
    (`r11_jpeg_frames_vary_in_length_and_loop`,
    `r11_jpeg_skipped_periods_jump_through_the_loop`,
    `r11_jpeg_write_frame_copies_the_stored_bytes`,
    `r11_test_pattern_jpeg_needs_the_fixtures`, run with and without
    `--features cam-fixtures`); `./build.sh esp32` and `./build.sh
    esp32s3` build (about 54 KB more flash).
  - [x] Payloads: `cam_jpeg_stream` (ESP32-CAM; `cam_stream` stays
    RGB565) starts a `TestPattern` source with `SourceConfig::jpeg(240,
    240, 100)` on `app/cam/jpeg`: the fixtures' 25–29 chunks a frame make
    at most 290 ESP-NOW messages a second, within the 1 000-a-second budget
    (a frame may grow to 100 chunks); stats on `app/cam/stats`, restart on
    `RouteStopped` — `cam_jpeg_stream` `tests::*`
    (`config_bytes_are_a_240_jpeg_at_100_ms`,
    `fixture_frames_are_25_to_29_chunks_within_budget`,
    `source_is_the_test_pattern_until_the_camera_lands`,
    `events_accumulate_and_a_stop_asks_for_a_restart`,
    `stats_encoding_is_three_le_words`, `host_stub_start_fails_cleanly`).
    `cam_jpeg_view` (badge) brings the panel up with the shared `gc9a01`
    crate (moved out of `cam_view`, whose tests still pass), reassembles
    `app/cam/jpeg` into three 8 KiB slots (fill, newest complete,
    decoding: in-order continuation only, a gap or a new first chunk drops
    the frame in progress, a complete frame not yet decoded is superseded
    by a newer one, the decoding slot is never written), decodes the newest
    frame with `mw-jpeg` four MCUs per call, and sends each strip as
    `CASET`/`RASET` (D/C low command, D/C high parameters), `RAMWR` and the
    pixels in transfers of at most 3 840 bytes, one in flight at a time;
    stats on `app/cam/view_stats` — `cam_jpeg_view` `reasm::tests::*`
    (`in_order_frames_complete_and_are_taken_newest_first`,
    `a_gap_abandons_the_frame_and_its_rest_is_dropped`,
    `a_new_first_chunk_abandons_the_frame_in_progress`,
    `duplicates_are_dropped_without_losing_the_frame`,
    `oversize_malformed_and_foreign_chunks`,
    `single_chunk_frames_and_counters_saturate`,
    `lossy_reordered_delivery_only_ever_yields_whole_frames`),
    `pipeline::tests::*` (`a_full_width_strip_is_window_ramwr_and_two_parts`,
    `smaller_images_are_centred_and_parts_never_exceed_max_dma`,
    `errors_abandon_the_frame`, `events_out_of_place_are_ignored`),
    `tests::*` (`memory_fits_one_page_with_the_stack`,
    `stats_fold_the_reassembler_and_encode_as_le_words`,
    `received_fixture_frames_decode_in_bounded_steps`,
    `host_stub_bring_up_backs_off_and_frames_still_reassemble`);
    `gc9a01` `tests::*`; `abi-check` `tests/payloads.rs`
    (`rust_cam_jpeg_stream_example`, `rust_cam_jpeg_view_example`,
    `cam_jpeg_view_fits_one_standard_page`,
    `p5_forbid_unsafe_code_examples_export_the_abi`);
    `scripts/check-all.sh`.
  - [x] `payload-sim` draws a payload's own SPI: `--panel-dc <pin>` feeds
    `spi_transfer`s on bus 0 (padded to the clocked length) to the panel
    with the D/C level of that GPIO output, and every board prints its
    fuel use (calls, most in one call, total; `wasm_host::FuelStats`) —
    `sim::tests::*` (`panel_dc_payload_spi_draws_on_the_panel`,
    `panel_dc_padding_bytes_are_pixel_data`,
    `panel_dc_pin_not_an_output_does_not_feed_the_panel`,
    `without_panel_dc_payload_spi_leaves_the_panel_alone`,
    `long_spi_transfers_render_their_head_only`); `tests/panel_dc.rs`;
    `tests/d10.rs` `d10_run_ends_with_the_payload_fuel_use`; `wasm-host`
    `tests/runtime.rs` (`w4_fuel_stats_record_every_call`,
    `w4_fuel_stats_count_a_dry_call_as_its_whole_budget`).
  - [x] End-to-end in `payload-sim` (`--peer`, `--virtual`, 1 000 000 fuel,
    64 KiB): the panel equals `mw-jpeg`'s host decode of the fixture frame
    last drawn, bit for bit; every frame after the bring-up is drawn; no
    call traps and the most any call needs is 294 354 fuel (about 15 M per
    frame in all); with 2 % message loss frames are dropped, none fails,
    and every 16-row band is black or a band of a fixture frame —
    `tools/payload-sim/tests/r14.rs`
    (`r14_jpeg_stream_is_decoded_bit_exactly_onto_the_panel_within_the_fuel_budget`,
    `r14_lossy_stream_drops_frames_without_trapping_or_misdrawing`).
  - [x] On hardware (ESP32-CAM to badge): the badge decodes and draws the
    stream (`cam_jpeg_view: frame N drawn`); since R15 the frames are the
    OV2640's, behind `SourceKind::Camera` (manual hardware run, see R15).
- [ ] R15 The real camera: the ESP32-CAM's OV2640 behind
  `SourceKind::Camera`. The payload sets the sensor up (power, XCLK on
  PWM, SCCB registers over I2C); the host only receives what the sensor
  clocks out, by DMA, and publishes each JPEG through the source-route
  chunker.
  - [x] ABI: a camera `route_source` config is 21 bytes, the JPEG
    `SourceConfig` then `CameraPins` (D0..D7, VSYNC, HREF, PCLK, distinct);
    the test pattern keeps exactly 10; anything else, a camera config
    that is not JPEG, or repeated pins is `InvalidArgument` before the
    device is called; `Device::route_source` receives a `Source` carrying
    the pins; the PWM ceiling is 40 MHz —
    `wasm_abi::route::tests::camera_config_layout_and_rules`;
    `wasm_abi::periph::tests::pwm_rules`; `wasm-host`
    `abi::tests::route_source_checks_arguments_before_pointers`,
    `tests/abi4.rs` `r15_camera_source_passes_its_pins_and_needs_21_bytes`,
    `tests/abi3.rs` `x3_pwm_open_set_stop_and_bad_args`; `mw-payload`
    `route::tests::camera_needs_jpeg_and_distinct_pins_and_reaches_the_host`,
    `pwm::tests::open_validates_before_the_host`.
  - [x] Board pin map and claims (ESP32 = ESP32-CAM): PWM timer 0
    channels 0..3 on GPIO 0, 4, 13, 14, I2C bus 0 on SDA 26 / SCL 27, a
    camera port; other chips none (`Unsupported`; since E24 the ESP32-S3
    maps I2C bus 0 to SDA 5 / SCL 6); PWM, I2C and camera
    pins are owned exclusively, checked in their direction (camera inputs
    may be input-only), refused to `gpio_*`, and released per owner; the
    LEDC plan gives each frequency the most duty bits its divider allows
    (2 at 20 MHz) and rounds the 16-bit duty with exact ends —
    `esp_base::chip::tests::r15_board_pin_map_wires_the_esp32_cam_sensor`;
    `periph::claims::tests::r15_pwm_i2c_and_camera_pins_are_owned_and_exclusive`;
    `periph::pwm::tests::*`
    (`r15_camera_clocks_get_the_bits_the_divider_allows`,
    `duty_rounds_to_the_nearest_step_with_exact_ends`).
  - [x] Capture core (pure): the I2S camera-mode sample bytes are
    extracted from whole DMA words in both FIFO layouts; the assembler
    finds `FF D8` … `FF D9` across every split of the stream (stuffed
    `FF 00`, fill `FF FF` and restart markers inside), stops at the end of
    the frame, and reports a frame larger than the buffer as overflow and
    seeks again, never a truncated frame —
    `esp_base::camera::tests::*` (`r15_extract_takes_the_sample_bytes_of_whole_words`,
    `r15_assembler_finds_the_frame_in_one_feed`,
    `r15_assembler_is_split_proof`,
    `r15_assembler_reports_overflow_and_seeks_again`,
    `r15_assembler_through_the_dma_layout`).
  - [x] Camera route pacing: a due frame asks for a capture; its length
    becomes every chunk's `total`, the chunks are sent from the frame
    buffer, one sequence number per frame; a failed capture (overflow,
    timeout, hardware) drops the frame and whole missed periods; stale
    capture results are ignored; a camera route needs JPEG and chunks that
    fit one ESP-NOW message —
    `esp_base::route::source::tests::*`
    (`r15_camera_frames_are_captured_when_due_then_sent_from_the_buffer`,
    `r15_a_failed_capture_drops_the_frame_and_waits_a_period`,
    `r15_camera_routes_need_jpeg_and_air_sized_chunks`);
    `route::sources::tests::r15_camera_routes_ask_for_a_capture_then_send_its_chunks`.
  - [x] ESP32 shell: PWM on LEDC high-speed timer 0 (`LEDC_HS_SIG<n>` routed
    through the pin bank), I2C on I2C0 (open drain, pull-up), and I2S0 in
    camera mode with `DMA_I2S0` (receive FIFO mode 1, two samples per
    32-bit word; data lines on `I2S0I_DATA_0..7` and `8..15`, HREF on
    `H_ENABLE`, PCLK on `WS`, `H_SYNC`/`V_SYNC` held high, VSYNC claimed)
    configured through esp-hal's I2S driver plus single-bit PAC fields, so
    no `unsafe`; a 16 KiB DMA ring and an 8 KiB frame buffer allocated
    once from the heap at the first camera route (`NoResources` if short);
    capture in the radio task, bounded by 600 ms, yielding while the ring
    is empty; overflow and overrun drop the frame; the first captured
    frame of a boot and every 64th are mirrored on the serial links as
    `dbg/cam/jpeg` chunks — `./build.sh esp32` and `esp32s3` build, both
    chips' clippy is clean; verified on hardware (below).
  - [x] Payload `cam_ov2640_stream` (ESP32-CAM): PWDN (GPIO 32) low, XCLK
    20 MHz on PWM timer 0 channel 0, I2C bus 0 at 100 kHz; a pure
    sequencer then waits 10 ms, reads PID/VER (two transfers, no repeated
    start) and logs them, soft-resets (300 ms), writes the 219-entry table
    in slices of at most 32 writes per call — Zephyr's `default_regs`
    (Apache-2.0), JPEG at `QS` 15, UXGA input cropped to the centred
    1200×1200 square (offset x 200) scaled to 240×240, `CLKRC` 0x00 and
    `R_DVP_SP` 0x08 (esp32-camera's JPEG clock; with the doubler and auto
    divider the PCLK outran the ESP32's I2S and bytes were lost) — waits
    30 ms and starts `Route::camera` on `app/cam/jpeg` every 500 ms
    (2 frames/s; an 8 KiB frame is 50 chunks, 100 ESP-NOW messages a
    second); a wrong ID or bus error backs off 100–800 ms and restarts,
    giving up after 5 in a row; a stopped or refused route retries on the
    2 s stats tick; stats on `app/cam/stats`. Deploy build: byte pages,
    6 144 bytes of memory, 7 801-byte image — `cam_ov2640_stream`
    `bringup::tests::*`, `ov2640::tests::*`, `tests::*` (27, e.g.
    `happy_path_order_id_then_reset_then_whole_table_then_route`,
    `wrong_id_backs_off_without_resetting_and_gives_up`,
    `a_bus_error_mid_table_restarts_from_identify_and_rewrites_everything`,
    `window_registers_for_240x240`, `every_pclk_setting_is_the_esp32_one`,
    `camera_config_is_the_21_bytes_with_the_ai_thinker_pins`,
    `an_8k_frame_at_500_ms_stays_within_the_espnow_budget`,
    `host_stub_init_fails_cleanly`); `abi-check`
    `rust_cam_ov2640_stream_example`,
    `cam_ov2640_stream_deploy_build_fits_the_esp32`; `check-all.sh`
    (reproducible build).
  - [x] `payload-sim`: an OV2640 SCCB model at 0x30 on I2C bus 0 (banks,
    PID 0x26 / VER 0x42, COM7 soft reset); the camera route stays
    `Unsupported` (no image sensor model); the payload's whole bring-up
    runs against it (222 writes, final registers 240×240 JPEG, 5 917 fuel
    at most in one call) and retries the refused route without trapping —
    `sim::periph::ov2640::tests::*`, `sim::periph::tests::i2c_bus_0_carries_the_ov2640`,
    `tests/ov2640.rs` `ov2640_bring_up_writes_the_whole_table_and_tries_the_camera_route`;
    `tests/r10.rs` (camera still `Unsupported` with a valid 21-byte config).
  - [x] Badge viewer: frames change size from frame to frame and smaller
    ones are centred; a smaller frame after a larger one first blacks out
    the bands it does not cover (in transfers of at most 3 840 bytes), so no
    stale pixels remain; frames wider or taller than the panel are refused
    and the next drawn — `cam_jpeg_view` `pipeline::tests::*`
    (`bands_and_image_tile_the_panel_exactly`,
    `a_smaller_frame_after_a_larger_one_blacks_out_its_border_first`,
    `size_changes_between_frames_draw_each_frame_in_its_own_window`,
    `a_frame_larger_than_the_panel_is_refused_and_the_next_one_drawn`),
    `tests::frames_changing_size_are_each_drawn_centred_on_black`. Image
    25 714 → 26 353 bytes, memory unchanged.
  - [ ] On hardware (manual run, not regression-tested): ESP32-CAM logs
    PID 0x26 VER 0x42, captures 240×240 JPEGs of 2–5 KB in 80–140 ms
    (DMA 4–12 KB per capture), streams them at 2 frames/s; the badge
    decodes and draws them in about 2.0 s each; a mirrored frame decodes
    with PIL to a 240×240 image. Open: re-verify after the final flash.

### Serving requests (ABI 5, M…)

Payloads answer requests, not only publish and subscribe, so a unit's
payload can implement a request contract such as the S88 phase commands
(`unit/<node>/phase/<em>.<phase>`). A payload registers a key with
`serve`, learns its device's node id with `node_id`, and answers in its
`on_request` export; the device routes requests on served keys to
`wasm_host::Payload::request` and answers the caller with the reply or
the payload's `HandlerError`. Nothing is allocated per request: the
payload's `mw_alloc` provides one buffer holding a 16-byte meta block
(sender and deadline; never a principal), the body and the reply space.
The contract is `wasm_abi::serve`, pure and heap-free.

- [x] M1 ABI 5 is a superset of ABI 4: `serve` (2 params) and `node_id`
  (1) are appended to `wasm_abi::IMPORTS`, `on_request` is an optional
  export of six `i32` parameters and an `i32` result, `ABI_VERSION` is 5,
  ABI 1–4 modules load unchanged, and an ABI 4 host (the ABI 4 prefix)
  does not know the new imports, so such a payload fails to load with an
  unknown import instead of running half wired —
  `wasm_abi::tests::revisions_are_prefixes_of_the_import_table`,
  `an_abi4_host_does_not_know_the_abi5_imports`;
  `wasm-host/tests/abi4.rs` `r1_every_import_links_and_older_revisions_still_load`;
  `wasm-host/tests/abi5.rs` `s10_abi5_imports_are_unknown_to_an_abi4_host`.
- [x] M2 The request rules are pure and tested without an interpreter:
  the buffer layout (meta, body, reply), the meta block encoding (flags,
  deadline, sender; unknown flags and short blocks refused), the result
  code (a length within the offered capacity, a negated `HandlerError`
  code, anything else `Internal`), the served-key table and the
  `node_id` target range — `wasm_abi::serve::tests::*`;
  `wasm-host` `abi::tests::abi5_serve_slots_node_id_and_request_ranges`,
  `link::tests::serve_needs_request_exports_and_the_device`,
  `node_id_checks_the_range_and_the_device`.
- [x] M3 `wasm-host` serves a request end to end: the body and meta reach
  the slot, the reply comes back; an unserved key is `NotFound` and an
  oversized body `InvalidRequest` without calling the payload; a declined
  or out-of-memory buffer is `Unavailable`; a reply longer than offered or
  an unknown code is `Internal` and copies nothing; running out of fuel in
  `on_request` traps and poisons; `serve` checks keys, bounds, the eight
  slots, the exports and the device; a board without the ABI 5 methods
  answers `Unsupported` — `wasm-host/tests/abi5.rs` `s1`–`s9`.
- [x] M4 `payload-sim` takes `!req <key> [<hex>]`, hands it to the board
  serving the key and prints the reply or the error; `--node` sets the
  node id — `payload-sim` `sim::tests::abi5_req_commands_node_option_and_reply_lines`;
  `tools/payload-sim/tests/abi5.rs` `s11_req_reaches_the_serving_payload_and_prints_the_reply`,
  `s11_the_default_node_is_one`.
- [x] M5 The Rust SDK serves safely: `serve::serve`, `serve::node_id`
  (the one new `unsafe` call site, writing exactly an owned 8-byte
  array), `Payload::on_request` with a `Request` (body, meta) and a reply
  slice, and `payload!(App, serve)` whose `on_request` only accepts
  regions inside its receive buffer; `payload!(App)` modules are unchanged
  — `mw-payload` `rt::tests::on_request_answers_from_the_receive_buffer`,
  `request_parts_bounds_every_region`, `alloc_follows_the_buffer_size`,
  `serve::tests::slots_hex_and_host_stubs`; example `serve_echo`
  (`tests::answers_node_then_body_or_buffer_too_small`); `abi-check`
  `tests::abi5_serve_needs_on_request_and_mw_alloc`, `tests/payloads.rs`
  `rust_serve_echo_example`.
- [x] M6 AssemblyScript authors have the same contract: `templates/serve.ts`
  and the template README's ABI 5 section, compiled and validated by
  `payloads/scripts/check-all.sh` — `abi-check` `tests/payloads.rs`
  `as_serve_template`.
- [x] M7 Firmware routes requests on served keys to the payload (esp-base,
  rp-base; conagotchi runs esp-base's shell and gets it when it moves to
  this middleware): `Device::serve` accepts any non-`sys` key
  (`esp_base::serve::servable`; wasm-host keeps the live table of eight),
  `node_id` returns the `sys/info` node id, and the shell answers with
  `Payload::request`'s reply through the shared pure routing
  `esp_base::serve` (sys keys first, a trap as `Internal` and the payload
  stopped, a stopped payload's keys `Unavailable`), and says so in
  `sys/info` (`Caps::SERVE`, S12). Serial requests only: ESP-NOW admits
  update keys alone (E25). On hardware: Q24-Q27 —
  esp-base `serve::tests::m7_*` (E25); rp-base `requests::tests::m7_*`
  (V20); `loader::tests::m7_device_info_carries_trailing_capabilities_after_the_node_id` (S12).
- [x] M8 The browser simulator serves requests like a board: each device
  has a node id (default `0000000000000001`, a `SimBus` gives every unit
  the next), `serve` is accepted, `adc_read` reads a level set from the
  page, and `request(key, body, meta)` answers through
  `Payload::request`; a `SimBus` routes requests by the key's node id,
  delivers publications between units and to listeners after the
  publishing call returns, and takes units off the network — `cargo test -p protocol-wasm simulator`: "q19_a_phase_unit_serves_its_phase_under_its_node_id", "adc_levels_are_set_from_js_and_clamped"; `web/test/recipe.run.test.ts`: "gives each unit a distinct node and routes requests by the key's node", "publishes each unit's state reports on the bus and delivers to other units' subscriptions".

### LED strips (ABI 7, LS…)

Payloads drive WS2812-style one-wire RGB LED chains (WS2812B, SK6812 and
compatibles), such as the Conagotchi badge's eight LEDs on GPIO45
(conagotchi-badge-ui FR-57, upstream item U4). The payload names the data
pin and the chain length and sends whole frames of G, R, B bytes; the host
generates the pulse train, so a payload never times a pulse and the
interpreter's speed does not matter. A write is synchronous and bounded:
at most `ledstrip::MAX_LEDS` (64) LEDs of about 30 µs each, plus the
`ledstrip::RESET_US` (300 µs) latch gap the host waits out before a frame
that follows the previous one too closely. The contract is
`wasm_abi::ledstrip`; strips raise no events.

- [x] LS1 ABI 7 is a superset of ABI 6: `ledstrip_open` (2 params),
  `ledstrip_write` (3) and `ledstrip_close` (1) are appended to
  `wasm_abi::IMPORTS` after ABI 6's `route_bridge` (`ABI6_IMPORTS` marks
  the ABI 6 prefix, so the strips take neither a slot nor a revision of
  the serving or bridge imports), `ABI_VERSION` is 7, ABI 1–6 modules
  still load because imports are checked by name and signature only, and
  an ABI 6 host does not know the strip imports —
  `wasm_abi::tests::revisions_are_prefixes_of_the_import_table`,
  `an_abi4_host_does_not_know_the_abi5_imports`;
  `wasm-host/tests/abi7.rs` `ls1_every_import_links_and_abi6_payloads_still_load`,
  `ls1_wrong_signatures_are_refused`; `wasm-host/tests/abi4.rs`
  `r1_every_import_links_and_older_revisions_still_load`; `abi-check`
  `tests/payloads.rs` `abi4_examples_import_nothing_newer`;
  `web/test/protocol.test.ts` "mirror middleware::wasm_abi".
- [x] LS2 Arguments are validated in one place before any pointer: pin
  `0..=255`, count `1..=MAX_LEDS`, handle `< MAX_LEDSTRIPS` (2), frame
  length a non-zero multiple of 3 of at most `MAX_FRAME` (192) bytes; the
  frame is copied out of guest memory into a host buffer before the device
  runs; device errors reach the payload as codes, a device handle outside
  `0..MAX_LEDSTRIPS` as `NoResources`, and a board without strips answers
  `Unsupported` — `wasm_abi::ledstrip::tests::*`;
  `abi::tests::ls2_ledstrip_write_checks_arguments_before_pointer`;
  `wasm-host/tests/abi7.rs`
  `ls2_open_write_close_pass_parsed_arguments_and_frame_bytes`,
  `ls2_bad_arguments_never_reach_the_device`,
  `ls2_device_errors_rogue_handles_and_defaults_reach_the_payload_as_codes`.
- [x] LS3 The ESP firmware's pure encoder turns G, R, B bytes into RMT pulse
  codes, one per bit, most significant bit first, with the WS2812 timing
  at 80 MHz (T0H 400 ns / T0L 850 ns, T1H 800 ns / T1L 450 ns) and the last
  code's low phase of length 0 as the end marker; a frame that does not
  fit the output is refused, and the latch wait is bounded by `RESET_US`
  and the transmit wait by the frame's wire time plus a margin —
  `esp_base::ledstrip::tests::ls3_*` (`ls3_timing_is_whole_ticks_at_80_mhz`,
  `ls3_code_values_match_the_rmt_layout`,
  `ls3_bytes_are_sent_msb_first_with_an_end_marker`,
  `ls3_a_whole_led_is_24_codes_in_grb_order`,
  `ls3_a_frame_that_does_not_fit_is_refused`,
  `ls3_encode_into_builds_the_callers_code_type`,
  `ls3_deadline_covers_the_wire_time`,
  `ls3_latch_wait_is_bounded_and_wrapping_safe`).
- [x] LS4 The firmware checks the data pin like `gpio_output` and claims
  it for the strip (a pin held by SPI, UART, PWM, I2C, the camera or a
  route is refused, and `gpio_*` on a strip pin is refused), drives one
  strip on RMT channel 0 with the whole frame in channel memory (no CPU
  refills a radio interrupt could delay), refuses a longer chain with
  `Unsupported` (8 LEDs on ESP32-S3, 10 on ESP32: four 48- or 64-word
  blocks), and releases the pin when the strip closes or the payload
  stops — `esp_base::ledstrip::tests::ls4_*`
  (`ls4_capacity_is_what_fits_channel_ram`, `ls4_limits_are_validated`,
  `ls4_handles_are_bounded`, `ls4_open_reopen_and_close`,
  `ls4_two_strip_boards_hand_out_two_handles`,
  `ls4_frames_are_checked_against_the_strip`);
  `periph::claims::tests::ls4_ledstrip_pins_are_driven_owned_and_exclusive`.
  The release on payload stop is the pin lease's drop in the shell and is
  not regression-tested.
- [x] LS5 The ESP firmware builds for ESP32 and ESP32-S3 with strips, and for
  ESP32-C3 (no payload runtime there, so no strip import is served) —
  `firmware/build.sh esp32`, `esp32s3`, `esp32c3`.
- [x] LS6 Both simulators implement strips, so payloads using them can be
  tested off hardware: `payload-sim` and the browser simulator record each
  strip's last frame and make it observable (`payload-sim` prints a
  `ledstrip<h> #rrggbb …` line per write and the final colours at the end
  of a run; the browser simulator raises `ledstripOpen` / `ledstrip` /
  `ledstripClose` events and answers `ledstrips()`) — `payload-sim`
  `sim::ledstrip::tests::*`, `tests/ls6.rs`
  `ls6_ledstrip_frames_in_the_simulator`; `protocol-wasm`
  `simulator::tests::ls6_device_strips_record_frames_and_hold_their_pin`,
  `ls6_payload_drives_a_strip`, `simulator::ledstrip::tests::*`;
  `web/test/ledstrip.test.ts`.
- [x] LS7 The payload SDK offers a safe LED-strip wrapper that validates
  with the ABI parsers before calling the host and encodes colours into a
  fixed buffer, with no new `unsafe` — `mw-payload` `ledstrip::tests::*`
  (`grb_is_wire_order`, `encode_writes_grb_per_led`,
  `encode_refuses_empty_and_oversized_frames`,
  `open_validates_before_the_host`, `writes_validate_before_the_host`,
  `frames_are_checked_against_the_strip`); `abi-check`
  `tests::ledstrip_imports_need_no_on_irq`.
- [x] LS8 The `ledstrip` example (a moving rainbow on `COUNT` LEDs, data pin
  from a constant) builds for `wasm32` with the payload scripts and
  validates against the ABI — `ledstrip` `tests::*`
  (`wheel_hits_the_primaries`, `rainbow_moves_with_the_offset`, …);
  `abi-check` `tests/payloads.rs` `rust_ledstrip_example`,
  `ledstrip_fits_the_badge`; `payloads/scripts/check-all.sh`.
- [ ] LS9 On hardware (manual run, not regression-tested): the badge shows
  the rainbow on its eight LEDs on GPIO45.

### Node manifests, payload channels and bindings (MF…, CH…, BD…, PR…, AD…)

Payloads use a node's features through the ABI's flat `mw.*` imports, and
until now chose route kinds and literal keys themselves; a browser learnt
what a node supports only from 32 `sys/info` capability bits and, on an
ESP32, the fixed `sys/board` layout. This section adds three parts that
meet in `wasm-host`:

1. **Manifest** (firmware → host). Every node answers `sys/manifest`
   (`middleware::loader::manifest`): the import groups it serves, its
   buses and their limits, each source and sink with the parameter ranges
   it takes, its links and runtime limits. It is built from consts next to
   the board's `Device` implementation, and `sys/info`'s `Caps` are
   derived from it (`Manifest::caps`), so the two never disagree.
2. **Channels** (payload → runtime). A payload declares named logical
   channels in a `mw.channels` custom section, covered by the image
   signature, and opens them by name (ABI 8).
3. **Bindings** (host → node). A separately signed record maps each
   channel to a local source, a key, a key from one other node, or an
   adapted stream, so a payload is rebound without re-uploading it. The
   browser reaches a board's network through the connected board; its
   one transport of its own is the browser mesh (BM, below), which links
   pages to each other and carries channel data only.

#### Manifest (MF…)

`[version 1][abi u16]`, then `[tag u8][len u8][body]` records: node id,
import groups (bitmask: gpio, timers, irq, spi, uart, dma, pwm, adc, i2c,
routes, serve, bridge, channels; a group means the board *does* something
with those imports, not only that the runtime links them), I2C buses with
their clock range, SPI buses, the IMU source (rate mask over
`IMU_RATES_HZ` for 3-channel samples, range mask, rate mask with the
magnetometer), the microphone source (rate mask, mode mask, highest gain),
frame sources (kinds, formats, largest frame), SPI sinks, one record per
link (id and kind: serial, usb, zenoh, espnow), limits (routes,
subscriptions, channels, message size). Unlike `sys/board`'s exact length,
decoding is forward compatible: an unknown tag is skipped and a known
record longer than its body keeps its known prefix.

- [x] MF1 The manifest is a pure, no-alloc codec: every record round
  trips; unknown tags are skipped and a longer known record keeps its
  prefix; a short known record, a record running past the end, a cut
  inside a record or another version is refused; at most four links are
  kept; the largest manifest fits one reply (`MANIFEST_MAX` = 384 bytes) —
  `middleware` `loader::manifest::tests::mf1_every_record_round_trips`,
  `mf1_unknown_tags_are_skipped_and_longer_records_keep_their_prefix`,
  `mf1_truncation_and_other_versions_are_refused`,
  `mf1_the_largest_manifest_fits_a_reply`.
- [x] MF2 `sys/info`'s capability bits are the manifest's
  (`Manifest::caps`: `SERVE` and `BRIDGE` from the groups, `SOURCE_IMU`
  and `SOURCE_MICROPHONE` from the sources; none without the runtime), and
  a source accepts exactly the configs it lists (the IMU separately with
  and without the magnetometer, since the FXOS8700CQ's hybrid mode halves
  its output data rate) — `loader::manifest::tests::mf2_caps_follow_the_groups_and_sources`,
  `mf2_sources_accept_exactly_what_they_list`.
- [x] MF3 Every base firmware answers `sys/manifest` through esp-base's
  dispatcher (`Context::manifest` replaces `Context::caps`; the reply
  carries `Context::node`; `NotFound` without one), each from a manifest
  next to its `Device` implementation that agrees with what that
  implementation accepts: every listed IMU and microphone config starts
  the board's own route (`ImuRoute::new`, `MicRoute::new`) and every
  config left out is refused by it (RT1050: 800 Hz only without the
  magnetometer); the buses listed are the pin map's and the next is not;
  a device that keeps the default `route_samples` lists no sampled
  source. The RT1050 answers it over Zenoh read-only, claimed only, like
  `sys/board`. The Colorlight 5A-75B gateware has no manifest yet and
  answers `NotFound`, as for `sys/board` (its `Caps::BRIDGE` stays a
  literal) — esp-base `dispatch::tests::mf3_manifest_carries_the_node_and_agrees_with_info`,
  `chip::tests::mf3_manifests_agree_with_the_profiles`;
  rp-base `chip::tests::mf3_the_manifest_agrees_with_the_pin_map`;
  firmware-imxrt `service::tests::mf3_the_manifest_agrees_with_the_sensor_routes`,
  `zenoh_mgmt::tests::zn4_a_claimed_board_answers_read_only_requests`,
  `zn4_an_unclaimed_board_answers_only_info_and_trust_info`;
  mw-posix-node `device::tests::mf3_the_manifest_lists_only_what_the_device_does`;
  payload-sim `sim::tests::mf3_the_manifest_agrees_with_the_simulated_board`,
  `tests/abi5.rs` `mf3_the_board_answers_sys_manifest` (`!req sys/manifest`);
  protocol-wasm `simulator::tests::mf3_the_manifest_agrees_with_the_simulated_board`.
- [x] MF4 Hosts read it: `mwctl manifest` prints one line per record
  (`report::format_manifest`; `Device::manifest`, `NotFound` from older
  firmware); protocol-wasm `decodeManifest` and `simulatorManifest`, the
  device loader's `manifest` action; the web `DeviceClient.manifest()`
  (null for `NotFound`) and the Device page's capability, manifest and
  board rows — mwctl `report::tests::mf4_manifest_lines_name_every_record`,
  `device::tests::mf4_manifest_is_decoded_or_not_found`;
  protocol-wasm `loader::tests::device_loader_passes_system_and_app_commands`;
  `web/test/nodeManifest.test.ts`: "decodes the simulator's manifest with
  its sources, rates and node", "reads sys/manifest, or null from firmware
  without one", "lists capabilities, the manifest's records and the board".
- [ ] MF5 On the RT1050-EVKB `mwctl manifest` lists the IMU at 50–800 Hz
  (50–400 Hz with the magnetometer) and the microphone at 8–48 kHz, over
  USB and over Zenoh.

#### Channels (CH…)

A payload declares its channels in a `mw.channels` custom section
(`middleware::wasm_abi::channels`): `[version 1][n]`, then per channel
its name (`a-z0-9_`, at most 24 bytes), direction, data kind (bytes,
samples, frames), the sensor, format mask, channel count and rate range a
samples channel accepts, and whether it is required; at most sixteen. The
section is part of the image, so the signed commit covers it. ABI 8 adds
`channel_open(name)`, which returns an input's subscription slot (the
first argument of `on_message`) or an output's handle (`OUTPUT_BASE +
index`), and `channel_publish(handle, data)`.

- [x] CH1 The section is a pure, no-alloc codec with a `const` encoder
  (the SDK builds it at compile time) and a custom-section walker shared
  with the runtime: declarations round trip; a cut, trailing bytes,
  another version, more than eight, a bad or repeated name, a bad field,
  reserved flags, the section twice or a broken section header are
  refused; a samples channel accepts exactly its sensor, formats,
  channels and rate range — `middleware` `wasm_abi::channels::tests::ch1_declarations_round_trip_through_the_section`,
  `ch1_malformed_sections_are_refused`,
  `ch1_sample_constraints_decide_what_a_channel_accepts`,
  `sections_walk_and_stop_on_a_malformed_header`.
- [x] CH2 ABI 8 is a superset of ABI 7: `channel_open` (2 params) and
  `channel_publish` (3) are appended to `IMPORTS`, `ABI7_IMPORTS` = 36,
  `ABI_VERSION` = 8; an ABI 7 host does not know them; ABI 1–7 payloads
  load unchanged — `wasm_abi::tests::revisions_are_prefixes_of_the_import_table`,
  `an_abi4_host_does_not_know_the_abi5_imports`;
  `wasm-host/tests/abi6.rs` `cl2_abi5_hosts_do_not_know_route_bridge_and_older_payloads_still_load`;
  `wasm-host/tests/abi8.rs` `ch2_an_abi7_host_does_not_know_the_channel_imports`.
- [x] CH3 `wasm-host` reads the declarations while compiling
  (`Compiled::channels`), refuses a malformed section
  (`LoadError::Channels`), and a module without one ignores any binding;
  the channel table is part of the W10 heap bound — `wasm-host/tests/abi8.rs`
  `ch3_a_malformed_section_is_refused_and_modules_without_one_ignore_bindings`;
  `payload-sim` `tests/heap.rs`.
- [x] CH4 `channel_open` answers the slot or the output handle,
  `Unsupported` for an unbound optional channel and `InvalidArgument` for
  an undeclared name; `channel_publish` publishes on the bound key and
  refuses an input or unbound handle — `wasm-host` `channels::tests::ch5_the_table_opens_inputs_by_slot_and_outputs_by_handle`;
  `tests/abi8.rs` `bd4_a_local_source_starts_on_the_internal_key_before_init`,
  `bd4_a_key_target_subscribes_and_an_unbound_optional_output_is_unsupported`.
- [x] CH5 The Rust SDK declares channels with `channels!{ name: in
  samples(mic, levels, 8000..=48000), level: out bytes optional }` (the
  one new `unsafe` attribute, `link_section` on the section static) and
  opens them with `Channel::open`; payload logic is written against the
  `Input`, `SampleInput` and `Output` traits and tested on the host with
  a fake output. Example `level_meter` names no key and no route —
  `mw-payload` `channel::tests::ch6_the_macro_declares_and_encodes_the_section`,
  `ch6_handles_route_messages_and_outputs_refuse_inputs`; `level_meter`
  `tests::declares_a_levels_input_and_an_optional_output`,
  `publishes_the_loudest_block_of_each_batch`; `abi-check`
  `tests/payloads.rs` `rust_level_meter_example` (inputs need
  `on_message`).
- [x] CH6 The browser reads and writes declarations (protocol-wasm
  `readChannels`, `encodeChannels`, `withChannels` for WAT payloads) —
  `web/test/binding.test.ts`: "reads the declarations back and
  round-trips a binding".

#### Bindings (BD…)

A binding record (`middleware::loader::binding`) names the image it is
for (SHA-256) and a version, and maps channel names to targets: `Local`
(a `route_source` config the runtime starts), `Key`, `Remote { node,
key }`, or `Adapted { inner, adapter }`. It is installed with
`sys/payload/bind` (the record, optionally `[version][signature]` over
`"mw-binding-v1\0" || node id || image sha256 || version ||
sha256(record)`) and
read back with `sys/payload/binding`. It applies at the payload's next
start, so a payload is rebound without being uploaded again. A local
source publishes on the node-internal key `ch/<name>`: the node delivers
those publications to its own payload and sends them on no link.

- [x] BD1 The record is a pure, no-alloc TLV codec of at most 1 KiB:
  every target round trips; truncation, trailing bytes, another version,
  more than eight entries, bad or repeated names, sys keys, unknown
  targets, configs `route_source` would refuse and nested adaptation are
  refused; `ch/...` keys are internal — `loader::binding::tests::bd1_*`.
- [x] BD2 A bind body is the record and an optional trailer of the same
  version. Unclaimed devices take any binding; a claimed one needs the
  version above the stored binding's, whatever image either is for (so
  no earlier binding is replayed, not even after one for another image),
  a signature by the pinned key (Ed25519 or P-256) over a message naming
  this device's node id (a binding signed for one device is refused by
  every other) when one is sent or the request comes over a network, and
  accepts an unsigned one over serial. The RT1050's Zenoh gate admits only signed binds
  (claimed) and reads `sys/payload/binding` read-only; the dispatcher
  answers `NotFound` without the runtime — `loader::binding::tests::bd2_bind_bodies_carry_an_optional_signature_of_the_same_version`;
  `loader::trust::tests::crypto::bd2_bindings_need_the_pinned_key_and_a_new_version_per_image`;
  esp-base `dispatch::tests::bd2_bind_is_an_action_and_binding_a_read`;
  firmware-imxrt `zenoh_mgmt::tests::bd2_over_zenoh_a_binding_must_be_signed_and_survives_a_reboot`.
- [x] BD3 The binding persists in a two-sector A/B region
  (`esp_base::binding_store`: magic, sequence, length, CRC; a cut save
  keeps the previous record): the ESP `binding` partition at `0x352000`
  (a table without it answers `Unavailable`), the RP maps at
  `0x1C2000` / `0x342000`, RT1050 blocks 9–10 (one sector per block,
  `RtFlash`'s binding window), posix-node sectors 130–131. A stored binding
  is used only for the image it names — esp-base `binding_store::tests::bd3_*`;
  firmware-imxrt `service::flash::tests::rt12_the_windows_reach_only_the_trust_and_payload_regions`,
  `layout::tests::rt3_*`; rp-base `layout::tests::v2_*`; mw-posix-node
  `layout::tests::pn5_regions_are_whole_sectors_and_do_not_overlap`.
- [x] BD4 The runtime resolves the binding before `init`
  (`Payload::instantiate_bound`): a local source starts through the
  device on `ch/<name>` with the I2C ownership rules of `route_source`
  and is subscribed; a key target is subscribed; an output records its
  key; a required channel unbound, a source that does not fit the
  declaration, an output bound to a source, two inputs on one key, too
  many keys, inputs without `on_message` and a route the device refuses
  fail the load (`LoadError::Bind`, naming the channel; the shells log
  it). Remote targets are PR3's, adapted ones AD's. Every
  shell (esp-base, rp-base, RT1050, posix-node) loads the stored record and
  passes it for the image it starts. `ch/...` belongs to the runtime: a
  payload's own `publish`, `subscribe`, `serve` and routes on it are
  `InvalidKey`, publications on it from any link are dropped
  (`esp_base::dispatch::route_publication`), the RT1050 declares no Zenoh
  subscriber for it and loops its local sources' publications back on
  the link-less `LinkId::LOCAL` — `wasm-host` `channels::tests::bd4_*`,
  `tests/abi8.rs` `bd4_*`; esp-base `binding_store::tests::bd3_a_binding_applies_only_to_its_image`,
  `bd3_perform_saves_reads_and_records_the_mark`,
  `dispatch::tests::publications_route_only_to_running_subscribed_payloads`;
  wasm-host `abi::tests::keys_reject_sys_and_malformed`; firmware-imxrt
  `zenoh_mgmt::tests::gap_payload_subscriptions_become_zenoh_declarations`.
- [x] BD5 Hosts check and install bindings: protocol-wasm
  `checkBinding(manifest, wasm, record)` lists issues with one-click
  fixes (required channel unbound, output on a source, wrong kind or
  sensor or format, a rate, mode or source the node does not offer, an
  entry for no channel) and suggests a local source the manifest offers
  and the channel takes; `encodeBinding`, `decodeBinding`,
  `bindingMessage`, `encodeBindBody`; the web Device page's Channel
  binding panel and `installBinding` (signed like an upload);
  `mwctl bind <wasm> CHANNEL=TARGET ... [--key]` and `mwctl binding` —
  protocol-wasm `binding::tests::bd5_*`; mwctl `bindspec::tests::bd5_*`,
  `device::tests::bd5_bind_stores_a_record_and_binding_reads_it_back`;
  `web/test/binding.test.ts`: "checks a binding against the manifest and
  fixes it in one click", "installs a binding on an unclaimed board and
  reads it back".
- [x] BD6 End to end in the simulators: `payload-sim --bind` runs
  `level_meter` with the fake microphone's levels on `ch/audio` and its
  readings on the bound key, a second binding of the same image changes
  the rate and the key, and no binding fails the load; the browser
  simulator does the same — `payload-sim` `tests/abi8.rs` `bd6_*`;
  `web/test/binding.test.ts`: "runs a bound payload in the simulator: the
  microphone's levels reach the output key".
- [ ] BD7 On the RT1050-EVKB: `level_meter` bound to the local
  microphone's levels reports levels matching SC8's; rebinding without
  re-upload changes them at the next start; an unsigned bind over Zenoh
  is refused.

#### Peers through the connected board (PR…)

A browser on a board's serial port reaches other nodes through that
board. The serial keys `sys/peer/<id16>/info`, `.../manifest` and
`.../board` (`middleware::loader::peers`; `@` is not a key byte, so the
per-node Zenoh form cannot travel on a serial link) are forwarded by the
board as a query to that node's `sys/info`, `sys/manifest` or `sys/board`
and the reply relayed back; `sys/peers` lists the node ids the board has
heard. A channel bound to `Remote { node, key }` subscribes to `key` and
takes publications only from `node`, as the link reports the sender.

- [x] PR1 Only those three read-only keys of another node are forwarded
  (not the board's own, nothing that changes a node, malformed ids
  refused); the RT1050 forwards them from its serial links over Zenoh
  (`ZenohLite::request_with` targeted at the node, 2 s) and answers
  `Unavailable` without a session or an answer; over Zenoh itself
  `sys/peer/...` and `sys/peers` are refused by the gate (the controller
  answers them only for serial links) — `middleware`
  `loader::peers::tests::pr1_only_read_only_keys_of_other_nodes_are_forwarded`;
  firmware-imxrt `zenoh_mgmt::tests::pr1_no_forwarding_from_the_network`.
- [x] PR2 `sys/peers` is `[n][id 8]*n` of at most sixteen nodes, newest
  last, from the senders of the samples the board received and the nodes
  that answered forwarded requests; boards that do not forward answer
  `NotFound`; `mwctl peers`, `mwctl manifest --of <id>` — `loader::peers::tests::pr2_the_peer_set_keeps_the_newest_and_round_trips`;
  mwctl `device::tests::pr2_peers_and_a_peer_manifest_come_through_the_board`.
- [x] PR3 A remote channel delivers only what its node sent
  (`Payload::deliver_from`; an unknown sender is refused); its output
  publishes normally; the RT1050 passes each Zenoh sample's sender,
  payload-sim the `--peer` board's node id. This is routing, not
  authentication: the sender is what the link reports, over Zenoh the
  publisher's own attachment, which nothing verifies (as `sys/peers` is
  what was heard). A channel whose data must be trusted needs a link that
  authenticates its peers. The browser mesh (BM4) is the same: a peer's
  node id is what the peer says it is — `wasm-host`
  `channels::tests::ch5_the_table_opens_inputs_by_slot_and_outputs_by_handle`,
  `tests/abi8.rs` `pr3_a_remote_channel_takes_its_node_only`; payload-sim
  `tests/abi8.rs` `pr3_a_remote_channel_takes_the_named_node_only`.
- [x] PR4 The browser lists the board's peers, reads a peer's manifest
  through the board (`DeviceClient.peers`, `peerManifestBody`), checks a
  remote target against the peers (`checkBinding`'s `peers`), offers peers
  in the binding panel, and `MixedNet` delivers a board's publications to
  the simulated units with the board's node as sender —
  `web/test/binding.test.ts`: "lists the board's peers, reads a peer's
  manifest and flags an unheard node", "delivers a board's publications
  to a simulated unit bound to it, and only its".
- [ ] PR5 On the RT1050-EVKB: a peer's manifest read through the board
  from the browser over Web Serial; `level_meter` bound to `mic/level` of
  a second node (`examples/zenoh_board.rs` acting as one).

#### Adapters (AD…)

A binding may put an adapter between a channel and its source
(`Target::Adapted { inner, adapter }`), so a payload declared for one
stream runs on a node that offers another. The adapters are pure,
stateful and in middleware (`stream::adapt`): `PcmToLevels { block }`,
`PcmToMuLaw`, `Decimate { factor }`, `ImuToMagnitude`. The runtime runs
the binding's adapter on each message before `on_message`.

- [x] AD1 `PcmToLevels` turns mono PCM batches into RMS/peak units of
  `block` samples (2..=4096, so one PCM batch always fits one levels
  batch), blocks aligned to multiples of `block` from sample 0 and
  spanning input batches, numbered as a levels route numbers them; a gap
  drops the block in progress and realigns — `middleware`
  `stream::adapt::tests::ad1_pcm_to_levels_spans_batches_and_matches_block_levels`,
  `ad1_a_gap_drops_the_block_in_progress_and_realigns`.
- [x] AD2 `PcmToMuLaw` keeps every unit and index; `Decimate` keeps the
  units whose index is a multiple of the factor (output index = input
  index / factor, rate / factor, timestamp of the first kept unit);
  `ImuToMagnitude` gives one channel, the magnitude of the acceleration
  (the batch format now admits a one-channel IMU stream); input an
  adapter does not take, or a malformed batch, is dropped and counted.
  The runtime applies the binding's adapter: a local source must fit the
  declaration after the adapter (else `BindError::Adapter`), a key or
  remote target is adapted message by message, and a message that
  completes no output reaches no `on_message` — `stream::adapt::tests::ad2_*`,
  `ad3_shapes_say_which_adapter_takes_which_stream`; `wasm-host`
  `channels::tests::bd4_bad_bindings_name_their_channel`, `tests/abi8.rs`
  `ad2_an_adapted_channel_gets_the_adapters_output`; payload-sim
  `tests/abi8.rs` `ad2_pcm_through_the_levels_adapter_reaches_a_levels_channel`.
- [x] AD3 The arithmetic is shared: the RT1050's microphone route uses
  middleware's levels and µ-law (the reference `g711.c` formulation, which
  middleware adopted from the board: a negative sample rounds toward −∞
  in the 14-bit shift), so a levels route and PCM through `PcmToLevels`
  agree; `checkBinding` knows which adapter turns which stream into which
  and says why one does not fit — firmware-imxrt
  `sensors::audio::tests::sc5_*`; `stream::samples::tests::sc1_mulaw_matches_g711_and_levels_are_fixed_point`;
  protocol-wasm `binding::tests::bd5_issues_name_the_channel_and_offer_a_fix`;
  `web/test/binding.test.ts`: "checks and runs PCM through the levels
  adapter for a levels channel".
- [ ] AD4 On the RT1050-EVKB: `level_meter` on the local 16 kHz PCM
  through `PcmToLevels` reads as SC8's levels route does.

### Browser mesh (`web/src/mesh`, protocol-wasm `mesh`; BM…)

Payloads run in the browser (`protocol-wasm` builds `wasm-host` into the
page), but a payload in one browser could not reach a payload in another.
Two or more browsers that open the page with the same room name now find
each other through a PeerJS-compatible signalling server, open WebRTC data
channels, and their payloads' channels (ABI 8) connect by name with no
binding made by hand. No signalling server is part of this repository
(`docs/browser-mesh.md` says how to run one), and no npm dependency was
added: the formats and rules are Rust (`web/protocol-wasm/src/mesh.rs`,
tested natively), and a thin TypeScript layer owns the `WebSocket` and the
`RTCPeerConnection` (`web/src/mesh/`), both injected so the tests run
against an in-memory server and paired fake data channels.

**On the wire.** One data-channel message is one raw frame, exactly as a
UDP datagram carries one (`middleware::udp`: no COBS, CRC-16). Channels
are ordered and reliable. Publish frames carry channel data; a frame has
no sender field, so the sender of everything on a connection is the node
its peer id names. A page's manifest lists the link as kind 4, `webrtc`.

**By name.** At payload start every declared channel the user has not
bound is bound to the key `room/<room>/<name>`: an output publishes there,
an input subscribes there and takes any sender. Peers therefore only
forward publications; nobody is rebound or restarted when a peer joins or
leaves. A binding the user made (a remote one too) is left as it is.

**The gate.** A publication leaves the page, or is taken from a peer,
only if its key is neither `sys/...` nor node-internal (`ch/...`,
`drv/...`) and it is at most 512 bytes. A peer may ask for `sys/info`,
`sys/manifest` and `sys/payload/channels` (the payload's `mw.channels`
section bytes); every other request is answered `NotFound`. Nothing from
a peer is passed to a request handler or written to a serial port. A
board connected on Web Serial publishes into the room under the same gate;
nothing from the room goes to a board.

**Not authenticated.** Anyone who knows a room's name can join it, and a
node id is what the peer says it is (as PR3 says of remote channels). The
room is therefore data only: no system keys, no control, no installs.
WebRTC's DTLS encrypts each link; it does not say who the peer is.

**Finding each other.** A node's id on the server is `mw-<room>-<node16>`
(the page's node id is eight random bytes kept in `localStorage`). The
page first asks the server for its peer list (`GET <path><key>/peers`, a
server started with `allow_discovery`). If the server refuses, the room
meets at a rendezvous: the page that registers the id `mw-<room>-hub` on a
second socket is the hub, every other page opens a data channel to it,
says its id, and receives the list of ids on every change. When the hub
goes, its members each wait a random time and try to register the id; the
first is the next hub. The lower id dials, so two offers never cross. A
node holds at most sixteen links.

- [x] BM1 A room name is 1 to 24 of `a-z`, `0-9`, `_`; a channel's room
  key is `room/<room>/<name>` and is always a valid key within
  `MAX_KEY_LEN` — protocol-wasm `mesh::tests::bm1_rooms_and_room_keys`.
- [x] BM2 `auto_binding` binds every declared channel an existing record
  leaves unbound to its room key and keeps the user's entries (image hash
  and version too); without a record it makes one for the image at version
  0. Two pages running payloads with a same-named output and input
  exchange data with no binding made by hand —
  `mesh::tests::bm2_unbound_channels_bind_to_their_room_key_and_user_entries_stay`;
  `web/test/mesh.test.ts`: "a payload's output reaches the same-named
  input in another browser, with the sender's node, and no binding made by
  hand".
- [x] BM3 The gate, both ways: `sys/...`, `ch/...` and `drv/...` keys,
  publications over 512 bytes, text messages and bytes that are not a
  frame are refused and counted; none of it reaches a board (no request,
  no publish frame on its port); a board's publications reach the room,
  its `sys/...` ones do not. `SimBus` no longer forwards node-internal keys
  between units either —
  `mesh::tests::bm3_the_gate_refuses_system_and_internal_keys_both_ways`,
  `bm3_oversize_and_malformed_messages_are_refused`; `mesh.test.ts`:
  "refuses and counts what a peer may not send, and none of it reaches a
  board; the board's publications reach the room", "the simulator bus
  keeps node-internal keys to the unit that published them".
- [x] BM4 Only the three hello keys are asked and answered; any other
  request is answered `NotFound` and counted. A peer's publications are
  taken only once its `sys/info` has named the node of its id, and are
  delivered with that node as sender (`deliver_from`); a peer whose
  `sys/info` names another node is dropped. This is routing, not
  authentication —
  `mesh::tests::bm4_only_the_three_hello_keys_are_asked_and_answered`;
  `mesh.test.ts`: "a peer whose sys/info names another node than its id is
  dropped".
- [x] BM5 The page's node id is random, kept in `localStorage`, never all
  zero, and replaced when what is stored is not an id; a second tab with
  the same id is told the id is in the room already. Peer ids name the
  room and the node; ids of other rooms, the hub and strangers are not
  peers — `mesh::tests::bm5_peer_ids_name_the_room_and_the_node`;
  `mesh.test.ts`: "is random, kept, and replaced when what is stored is
  not an id", "a second tab with the same node id is told so".
- [x] BM6 The lower id dials; an offer from a higher id, from another
  room or from a stranger is not answered —
  `mesh::tests::bm6_the_lower_id_dials_and_a_node_holds_sixteen_links`;
  `mesh.test.ts`: "an offer from the wrong side or from outside the room
  is not answered".
- [x] BM7 Signalling speaks the PeerJS server protocol in the shapes a
  stock `peerjs-server` relays (`OPEN`, `ID-TAKEN`, `ERROR`, `HEARTBEAT`
  every 5 s, `OFFER`, `ANSWER`, `CANDIDATE`, `LEAVE`, `EXPIRE`; a data
  connection with `serialization: "raw"`), with its own small JSON reader
  (strict, depth limited) and URLs built only from URL-safe parts. A
  dropped signalling socket is reconnected with the links kept —
  `mesh::tests::bm7_server_urls`,
  `bm8_peerjs_messages_have_the_servers_shapes`,
  `bm8_json_reads_and_writes_what_the_messages_need`; `mesh.test.ts`: "an
  unreachable server is a failure to join, and a dropped socket is
  reconnected with the links kept".
- [x] BM8 Discovery: the server's listing first; when refused, the
  rendezvous hub, which lists a member only under the id its offer came
  from; a member takes over when the hub leaves, and a newcomer then
  learns the room from the new hub — `mesh::tests::bm9_hub_messages`;
  `mesh.test.ts`: "a server that lists nothing: the first page is the hub,
  a newcomer learns the room, and a member takes over when the hub
  leaves", "a hub lists a member only under the id its offer came from".
- [x] BM9 A node links at most sixteen peers, lowest ids first; the rest
  of the room is listed, not dialled. Up to seventeen pages a room is a
  full mesh; beyond that some pairs are not linked (the page with the
  highest id is linked to nobody in a room of eighteen), and nothing is
  relayed — `mesh.test.ts`: "a node links sixteen peers; the seventeenth
  is listed, not dialled".
- [x] BM10 The Room panel beside the Editor's simulator: server, key and
  room, Join and Leave, this page's node id, each peer with its channels
  and how they pair with the page's (same name, opposite direction, kind
  and sample constraints that fit; a mismatch is shown, not enforced), and
  the counters. The simulated payload runs as this page's node on the
  panel's network, and a payload without a `mw.channels` section gets the
  declarations typed in the panel —
  `mesh::tests::bm10_a_peers_channels_are_compared_by_name`;
  `web/test/roomPanel.test.ts`.
- [x] BM11 A page's manifest lists the WebRTC link (kind 4, `webrtc`;
  readers that do not know the code keep it) — protocol-wasm
  `simulator::tests::bm11_a_page_in_a_room_lists_its_webrtc_link`.
- [ ] BM12 By hand, two real browsers: against a local `peerjs` server
  with `--allow_discovery`, against the public PeerJS server (the
  rendezvous path), and with a board on Web Serial in one of them.

Not in this change: authentication or signed channel data; room data to
boards; `sys/` over the room; TURN (browsers behind symmetric NAT do not
connect without one; the ICE list is an option of `Mesh`); relaying
between peers that cannot reach each other.

### Machine channels and control modules (ABI 9; MC…, CM…)

A payload that models a machine (axes, a spindle, switches, a turret, the
e-stop) needs the machine's signals, and must never get its hardware: no
registers, no step timing. ABI 9 adds no imports. It adds four channel
kinds a payload declares like bytes (`wasm_abi::channels::DataKind`
`Digital`, `Position`, `Setpoint`, `Segments`; their fixed-length
messages in `wasm_abi::machine`) and a binding target that names a
**control-module point** of the node (`loader::binding::Target::Driver`,
code 5). A node's native drivers own the points and the hardware behind
them (`posix-node`'s `driver`, PN16–PN19). The node lists its points on
`sys/manifest/cm` (`loader::control`), so a tool can see what it offers
and generate a model for it.

Segments are the seam for motion: a payload sends straight X/Z moves to
an absolute end point with a feed (or feed per spindle revolution); the
driver runs them in its own time base (the PL, a kernel driver,
LinuxCNC's motion controller, or the simulator's integrator) and reports
the queue's state (free slots, the last segment done, idle, stopped,
overrun). Back-pressure is that report, never a blocking call.

- [x] MC1 The machine messages are pure fixed-length codecs, each
  decoding only at its own length (9, 16, 4, 17 and 7 bytes, all
  distinct): `Digital`, `Position`, `Setpoint`, `Segment` (flags rapid,
  sync, flush; rapid and sync together refused) and `QueueState` (idle,
  stopped, overrun). *(middleware `mc1_*`)*
- [x] MC2 `mw.channels` takes kinds 3–6 with no sensor, formats or
  channel count, as for bytes; an unknown kind is `ChannelError::Field`,
  so a host of ABI 8 refuses a machine payload instead of starting it.
  `ABI_VERSION` is 9 with the import table of 8 (`ABI8_IMPORTS`).
  *(middleware `mc2_machine_channels_declare_like_bytes`,
  `revisions_are_prefixes_of_the_import_table`)*
- [x] MC3 The SDK's `channels!` takes `digital`, `position`, `setpoint`
  and `segments` and re-exports `wasm_abi::machine`. *(mw-payload
  `mc3_the_macro_declares_machine_channels`)*
- [x] MC4 A driver target is carried on the node-internal key
  `drv/<point>` (`binding::driver_key`): an input subscribes to it, an
  output publishes on it. `is_internal_key` covers `drv/`, so no link
  sends or delivers it, and a payload cannot name it itself (`publish`
  and `subscribe` refuse `drv/` as `InvalidKey`): only a binding reaches
  a point. A driver target is refused inside an adapter. *(middleware
  `bd8_*`; wasm-host `tests/abi9.rs`, `keys_reject_sys_and_malformed`)*
- [x] MC5 Room for a machine: since ABI 9 a payload declares up to 16
  channels (`MAX_CHANNELS`, 8 before), and a host may give it more than
  the default 8 subscriptions (`wasm_host::Limits::max_subscriptions`,
  `with_subscriptions`), never more than `wasm_abi::SLOT_MAX` (16): an
  input's handle is its slot, below the first output handle. Microcontroller
  hosts keep 8; `mw-posix-node` gives 16 and says so in its manifest's
  limits. The SDK's `Slot` takes slots up to `SLOT_MAX`. *(wasm-host
  `subscriptions_dedupe_and_cap`, `ch1_*`, `bd1_*`; mw-payload
  `slot_range_follows_slot_max`)*
- [x] MC6 A key or remote target cannot name a node-internal key (`ch/`,
  `drv/`) or a system key: only a driver target reaches a point, so its
  kind and direction are always checked (PN16), and only a local target
  starts a channel's source. Refused in `Binding::bind` and on decode.
  *(middleware `bd8_a_key_target_cannot_name_a_driver_or_channel_key`)*
- [x] CM1 `loader::control`: a point is a name (channel-name rules), a
  machine kind, a flow (in, out, both for a segment queue), a unit, a
  range and a scale (counts per mm); pages of at most 480 bytes under
  `sys/manifest/cm` (body: the page number), at most 64 points; the
  manifest's `CONTROL_MODULES` record (tag 12) gives the count and the
  pages. *(middleware `cm1_*`, `mf1_every_record_round_trips`)*
- [x] CM2 Tools read them: protocol-wasm `decodeControlPage`,
  `controlPageRequest`, `decodeManifest` `controlModules`, driver
  targets in `encodeBinding`/`decodeBinding`, the machine kinds in
  `readChannels`/`encodeChannels`; `checkBinding` refuses a machine
  channel bound to a local source, a driver point bound to a channel
  that is not a machine one, and a driver point on a node without
  control modules; `mwctl bind` takes `driver:<point>`. *(web
  `control.test.ts`; mwctl `bindspec`)*

### Node manifest to payloads (ABI 10, MF6)

- [x] MF6 A payload reads the node's manifest through the ABI 10 import
  `manifest(ptr, cap) -> i32`: it writes the bytes `sys/manifest` replies
  with (node id included) at `ptr` and returns their length. `cap` is the
  guest window; a negative `cap` or a window outside memory is
  `InvalidArgument` / `OutOfBounds`, a manifest longer than `cap` is
  `InvalidArgument` and nothing is written (never a partial manifest), and a
  device without a manifest is `Unsupported`. `ABI_VERSION` 10 adds one
  import (`ABI9_IMPORTS` = 38 is the ABI 9 prefix; `ABI10_IMPORTS` = 39). The
  board's manifest is built once by `shell::board_manifest` on esp-base, so
  `sys/manifest` and the import cannot disagree. SDK: `mw_payload::manifest`
  (`manifest()`, `manifest_bytes()`). *(middleware `wasm_abi` tests;
  wasm-host `abi::manifest_target` / `manifest_len`, `link` test
  `manifest_checks_the_cap_and_the_device`, `tests/abi10.rs`; abi-check)*

### JPEG decode in WASM (J…)

`payloads/jpeg` (`mw-jpeg`): the badge-side decoder of R14, a `no_std`,
heap-free, float-free, `#![forbid(unsafe_code)]` library a payload links.
A frame reassembled in linear memory is decoded in bounded steps under
wasmi's per-call fuel budget into RGB565 strips for the GC9A01.

- [x] J1 Baseline sequential Huffman JPEG, 8-bit samples (SOF0, and SOF1
  within the same limits): grayscale and YCbCr 4:4:4, 4:2:2 (h2v1) and
  4:2:0 (h2v2), any size from 1×1 to `MAX_DIMENSION` (2048) including
  sizes that are not a multiple of the MCU; APPn/COM skipped, a missing
  EOI accepted. Decoded output matches a floating point reference decode
  within a mean of 0.3 and a maximum of 3 levels per channel (observed
  0.17 and 3), at qualities 30, 75 and 95 and sizes up to 320×240 —
  `tests/codec.rs` (`full_scale_matches_reference_for_every_layout_size_and_quality`,
  `header_reports_geometry`, `missing_eoi_is_accepted`).
- [x] J2 Interoperability with libjpeg: Pillow-encoded fixtures decode
  bit-exactly for 4:4:4 and grayscale, and within 3 levels of ffmpeg's
  planes with replicated chroma for 4:2:2 and 4:2:0 (chroma is replicated,
  not interpolated like libjpeg's "fancy" upsampling); the fake camera's
  baked frames decode — `tests/fixtures.rs` (`libjpeg_444_matches`,
  `libjpeg_gray_matches`, `libjpeg_422_matches`, `libjpeg_420_matches`,
  `libjpeg_420_with_restart_markers_matches`, `baked_camera_frames_decode`).
- [x] J3 Restart intervals (DRI, RST0..RST7 in sequence; a wrong marker is
  `Malformed::Restart`) — `tests/codec.rs`
  (`restart_intervals_decode_like_the_reference`,
  `wrong_restart_marker_is_malformed`); `bits::tests::restart_checks_number`.
- [x] J4 Everything else is a clear error from `Decoder::new`:
  `Unsupported::{Progressive, Lossless, Hierarchical, Arithmetic,
  Precision, Components, Sampling, MultiScan, QuantPrecision, TableSlot,
  Dnl, TooLarge}` and `Malformed::*` for broken syntax — `tests/codec.rs`
  (`unsupported_and_malformed_headers`, `four_components_are_unsupported`,
  `arithmetic_conditioning_segment_is_unsupported`); `tests/fixtures.rs`
  (`libjpeg_progressive_is_unsupported`);
  `huffman::tests::rejects_overfull_and_mismatched_tables`.
- [x] J5 Incremental, fixed-size and borrowing: the `Decoder` struct
  (4 352 bytes on wasm32, independent of the image size; all-zero
  `Decoder::IDLE` for a `.bss` static, `start` re-fills it in place) holds
  tables, bit position, DC predictors, an MCU cursor and one MCU of
  samples; the JPEG slice is passed to each call (`InputChanged` if its
  length differs) and pixels go to the caller's strip buffer.
  `decode_blocks(n)`, `decode_mcus(n)` and `decode_mcu_row` return
  `Step::{Partial, Row(Strip), Done}` and give the same image for every
  step size; misuse (`BufferTooSmall`, `InputChanged`) leaves the state
  untouched — `tests/codec.rs` (`every_step_size_gives_the_same_image`,
  `idle_decoder_is_done_and_restarts_in_place`,
  `misuse_is_reported_without_losing_state`); `tests::decoder_size`
  (and a compile-time check in `examples/fuel_probe.rs`).
- [x] J6 Integer arithmetic: libjpeg's `jidctint` IDCT (within one level
  of the exact IDCT) and `jpeg_idct_4x4` for half scale, fixed-point
  YCbCr → RGB, RGB565 big-endian output (also RGB888) —
  `idct::tests::*` (`matches_float_idct_within_one_level`,
  `reduced_idct_is_the_2x2_average_of_the_full_idct`,
  `dc_only_block_is_flat`, `clamps_extremes`); `color::tests::*`;
  `tests/codec.rs` (`rgb565_is_rgb888_truncated_and_big_endian`);
  `tests/fixtures.rs` (`camera_frame_rgb565_matches_rgb888`).
- [x] J7 Half-scale output (`Scale::Half`, e.g. 240×240 → 120×120 for the
  centre window) within a mean of 0.5 and a maximum of 4 levels of the
  reference (observed 0.22 and 2) — `tests/codec.rs`
  (`half_scale_matches_reference`).
- [x] J8 Corrupt or truncated input never panics or loops: every loop has a
  fixed bound, arithmetic on coefficients wraps, and 10 000 seeded random
  mutations (byte flips, header flips, truncations, insertions, deletions,
  runs of `FF`/`00`) of valid files, decoded with overflow checks on at
  random scales, formats and budgets, end in `Done` or an error within one
  call per block; every truncation of a frame is an error, and a truncated
  frame keeps failing — `tests/fuzz.rs`
  (`random_corruptions_never_panic_or_hang`,
  `every_truncation_of_a_frame_is_handled`); `tests/codec.rs`
  (`truncated_data_is_an_error_that_sticks`);
  `idct::tests::huge_coefficients_do_not_panic`;
  `bits::tests::end_of_data_is_an_overrun_only_when_consumed`.
- [ ] J9 Fits the badge's budgets. Measured, not regression-tested
  (`examples/fuel_probe.rs`, wasmi with eager translation, 240×240 4:2:0):
  `start` 20 400 fuel; `decode_blocks(.., 1)` at most 41 200 (18 800 at
  half scale); a 4:2:0 MCU 74 500 on average (50 600 at half scale) on a
  noisy quality-80 frame and 56 600 (38 700) on the fake camera's
  quality-60 frames, i.e. about 0.8 M fuel per 240-wide MCU row. wasmi's
  lazy translation adds about 7 fuel per code byte to the first call that
  reaches a function (about 36 000 on the first `start`, 33 000 on the
  first decode call), more than a 50 000-fuel budget allows; `wasm-host`
  now translates eagerly at load (W10), so on it first calls cost no
  extra. Code size is
  about 14 KiB of wasm (target 12 KiB), the decoder state 4.3 KB, the
  4:2:0 strip 7 680 bytes at 240 wide.
- [x] J11 The badge payload (`cam_jpeg_view`) stays within its budgets:
  `decode_mcus(.., 4)` per call (worst case about 4 × 114 000 fuel on a
  noisy frame), `Decoder::start` in a call of its own, and every call of a
  run on the fixture stream under 600 000 fuel (294 354 measured) at the
  firmware's 1 000 000; one standard 64 KiB page holds the 16 KiB stack,
  three 8 KiB frame slots, the 7 680-byte strip and the decoder in `.bss`
  — `tools/payload-sim/tests/r14.rs`
  (`r14_jpeg_stream_is_decoded_bit_exactly_onto_the_panel_within_the_fuel_budget`);
  `cam_jpeg_view` `tests::received_fixture_frames_decode_in_bounded_steps`,
  `tests::memory_fits_one_page_with_the_stack`; `abi-check`
  `cam_jpeg_view_fits_one_standard_page`. (Now 259 985 fuel at most, see
  J12.)
- [x] J12 The badge deploys `cam_jpeg_view`'s byte-page build sized to
  its need, small enough that the firmware's heap check passes with room:
  memory fixed at 48 128 bytes (data and `.bss` 39 088 + 8 KiB stack,
  rounded up to 1 KiB; the fixture stream needs under 3 072 bytes of
  stack) from `[package.metadata.byte-pages]`, which
  `build-byte-pages.sh` reads; `mw-jpeg` without `half` (no reduced IDCT,
  `Unsupported::Scale` for `Scale::Half`), the SDK's panic-free paths
  (P7) and `opt-level = "s"` for the crate: image 30 878 → 25 714 bytes,
  23.3 KB of code, 13.2 M fuel per frame (15.0 M before; "z" for
  `mw-jpeg` measured 15.9 M and a larger image), 259 985 at most per
  call. Heap needed on the badge 164 291 bytes (W10) —
  `cam_jpeg_view` `tests::deploy_build_memory_is_whole_kib_and_holds_buffers_and_stack`;
  `abi-check` `cam_jpeg_view_deploy_build_declares_exactly_its_memory`;
  `tools/payload-sim/tests/heap.rs` (`cam_jpeg_view/b`); `mw-jpeg` tests
  with and without default features (`header_reports_geometry` checks the
  refusal); `payloads/scripts/check-all.sh` (builds it reproducibly and
  validates it).
- [x] J10 Built and checked with the payload workspace: unit, round-trip,
  interop and fuzz tests, clippy (wasm32 and host) and rustdoc with
  warnings denied, and the `fuel_probe` payload validated by `abi-check` —
  `payloads/scripts/check-all.sh`.

### S88 recipe model (Q…)

The payload editor began with one model per payload: a board, its pin
table and its logic. That suits one board doing one job. It does not
describe a procedure that spans several boards ("blink the status light,
then take a reading on the sensor board"), and it ties the procedure to
pins. The plant is now described the way ISA-88 (S88, IEC 61512-1) batch
control describes a plant: three models plus the procedural control
model. The rules live in the `recipe-core` crate (no_std, no heap, no
recursion, built for `thumbv6m-none-eabi` and for the browser through
protocol-wasm); the shapes live in the web model (`web/src/model/plant.ts`,
`procedural.ts`, `recipe.ts`).

From the top: the master recipe (process model, `recipe.ts`) names phase
classes; allocation rules (`recipe-core` `alloc`) instantiate it as a
control recipe (runtime binding, executed by the `recipe-core` engine over
the wire contract), which maps abstract phases to unit-specific phases;
those belong to the physical model of units, equipment modules and
control modules (`plant.ts`).

#### The models

- **Physical model.** A *unit* is one board: an id, a name, a *unit
  class* (an identifier recipes may constrain to), the node id
  `sys/info` reports once the unit is bound to a board (16 hex digits, or
  unbound), its board target, and its payload (Blocks workspace, flows,
  state machines). Its *control modules* are the rows of its pin table,
  checked by the firmwares' own pin rules as before. An *equipment
  module* is a named group of control modules on the unit (a control
  module belongs to at most one).
- **Procedural control model.** A *phase class* is the
  equipment-independent interface recipes ask for: an identifier and up
  to four whole-number parameters, each with a range (for example
  Blink(period_ms 10..10000, times 1..100), Measure(samples 1..16)). An
  *equipment phase* is a unit's implementation of a class on one of its
  equipment modules: a name, the range it accepts for every class
  parameter (inside the class's), and for each acting state of the phase
  state model optionally a flow of that unit's logic as the state's body.
  Every equipment phase runs the phase state model below on the unit.
- **Master recipe (process model).** A procedure of *unit procedures*
  (each optionally constrained to a unit class) and *steps*. A step runs
  one phase class with a value for every parameter inside one unit
  procedure; an *operation* label groups steps for the reader. Steps are
  joined by *transitions* into a sequential function chart. A step never
  names a board, a pin or a unit.
- **Control recipe.** A master recipe bound by allocation: each unit
  procedure to one unit, each step to one equipment phase of that unit.
  The engine executes it by commanding the bound phases.

Deviation from the coordinator's mapping: equipment phases live in the
procedural section of the document, keyed by unit and equipment module,
rather than inside each equipment module. Phase classes are shared by
recipes and units, so they cannot live in either; keeping the phases next
to them makes the procedural model one list the phase editor (round 8)
reads, and the references (unit, module, class, body flow) are checked
like any other.

#### Phase state model

The states and commands follow the example procedural-element state model
of ISA-88.00.01 §5.2 (IEC 61512-1, the figure of states and commands for
procedural elements). Pausing and Paused are left out: a phase here has no
breakpoints, and Hold covers stop-and-resume. Resetting is taken from the
PackML state model (ISA-TR88.00.02): ISA-88 resets straight to Idle, which
leaves the phase no state in which to put its equipment back. Every state
is *acting* (its logic runs and ends by reporting Done: Running, Holding,
Restarting, Stopping, Aborting, Resetting) or *quiescent* (Idle, Held,
Complete, Stopped, Aborted). Complete, Stopped and Aborted are *final*.
The recipe procedure follows the same model.

| state      | Start   | Hold    | Restart    | Stop     | Abort    | Reset     | Done     |
|------------|---------|---------|------------|----------|----------|-----------|----------|
| Idle       | Running |         |            |          |          |           |          |
| Running    |         | Holding |            | Stopping | Aborting |           | Complete |
| Complete   |         |         |            |          |          | Resetting |          |
| Holding    |         |         |            | Stopping | Aborting |           | Held     |
| Held       |         |         | Restarting | Stopping | Aborting |           |          |
| Restarting |         | Holding |            | Stopping | Aborting |           | Running  |
| Stopping   |         |         |            |          | Aborting |           | Stopped  |
| Stopped    |         |         |            |          |          | Resetting |          |
| Aborting   |         |         |            |          |          |           | Aborted  |
| Aborted    |         |         |            |          |          | Resetting |          |
| Resetting  |         |         |            | Stopping | Aborting |           | Idle     |

An empty cell rejects the input and leaves the state unchanged. States
have wire codes 0..10 in the order listed; commands 1..6 in column order.

#### Master recipe rules

The chart has no selection (alternative) divergence: a transition's only
condition is that its `from` steps' phases are Complete, a step ends at
most one transition and is started by at most one, and the chart is
acyclic. Parallel divergence (one transition starting several steps) and
convergence (one waiting for several) are allowed. The *initial* steps are
those no transition starts. These rules make the chart a marked graph in
which, by induction in topological order, every step runs exactly once
when every phase completes, which is the engine's termination argument.
Identifiers are unique ignoring case; arguments must name class
parameters, each once, every parameter given and in the class's range;
limits are 16 phase classes, 4 parameters, 4 unit procedures, 16 steps and
16 transitions. A unit procedure no step uses is a warning.

#### Allocation rules

A unit can host a unit procedure when it is online in discovery, is of
the unit class the procedure asks for (if any), and has, for every step of
the procedure, an equipment phase of the step's class whose ranges hold the
step's arguments. Among several such phases the smallest (equipment
module, phase name) by byte order wins; two steps that may be active at
the same time never share a phase, so the later one takes the next
suitable phase. Each unit hosts at most one unit procedure of a recipe (an
S88 unit runs one unit procedure at a time). Units are tried in byte order
of their ids and the first assignment in that order wins, so the result
depends only on ids and capabilities, never on listing order; the search is
an iterative depth-first search with a fixed move bound. A failure names
the first unit procedure no unit can host and, per unit, the first reason
(offline, wrong unit class, no phase of the class, an argument outside the
phase's range, every suitable phase taken by a concurrent step), or reports
contention when every procedure has candidates but there are too few
distinct units. Allocation assumes the bound phases are Idle.

#### Control-recipe engine

The engine is a pure state machine. Each input (an operator command, a
command's acknowledgement, a phase's state report, a unit leaving or
rejoining the discovery directory, or the passage of time) is applied at
the current time and yields the next engine and a bounded list of effects
(send a command to a phase, the procedure or a step changed, a command was
refused, a failure, an input ignored).

- **Steps.** Start activates the initial steps. An active step's phase is
  sent Start, with the step's arguments in class parameter order, once
  the phase is Idle; the step is *started* when that command is
  acknowledged and *done* when its phase reports Complete. A done step's
  phase is sent Reset to release it. A transition fires once, when all
  its `from` steps are done. The procedure is Complete when every step is
  done and every bound phase is back to Idle or unreachable.
- **Commands are level-triggered.** After every input the engine compares
  each bound phase's last known state with what the procedure's state asks
  for and sends at most one command per phase, only when none is
  outstanding, the unit is online, the state is known and the phase state
  model allows it. Holding or Held asks running phases to Hold; Restarting
  asks held phases to Restart; Stopping asks phases doing something to
  Stop; Aborting asks them to Abort; Resetting asks final phases to Reset.
  Hold, Restart, Stop and Abort go only to the phases of *involved* steps
  (active and started, or with a Start outstanding). The procedure moves
  on (Holding to Held, Stopping to Stopped, Aborting to Aborted, Restarting
  to Running, Resetting to Idle) when its involved phases have caught up.
- **Acknowledgement.** A command is acknowledged by its reply (accepted
  with the new state, or rejected with the current state) or by a state
  report naming its id, so a unit that can only publish still completes
  the handshake. Command ids increase; a report naming an id older than
  the last applied command is ignored as stale.
- **Failure policy.** A failure is *resumable* when the phase can still be
  held and restarted (no acknowledgement before the deadline, a transient
  state that does not settle in time, a reply of Unavailable,
  DeadlineExceeded or a transport error, a phase that holds itself, a
  unit with unfinished steps leaving the directory), and *unresumable*
  otherwise (NotFound, InvalidRequest, a started phase found Stopped,
  Aborted, Resetting or Idle without being told to, a phase exceeding its
  command budget). A resumable failure while Running or Restarting holds
  the procedure; an unresumable one while Running, Restarting, Holding or
  Held aborts it; otherwise a failure is only reported. A rejected command
  only updates the known state.
- **Timeouts.** Every command carries the acknowledgement timeout, which
  is also the request's timeout and so reaches the unit as its deadline.
  A transient state (Holding, Restarting, Stopping, Aborting, Resetting)
  has a settle timeout. A phase whose deadline passes becomes
  *unreachable*: its state is unknown, it no longer blocks Holding,
  Stopping or Aborting from finishing, and it blocks Restart until a
  report makes it known again. Running has no timeout.
- **Unit loss.** When the directory loses a unit (goodbye or TTL expiry),
  its phases become unreachable and nothing more is sent to it. If any of
  its steps is unfinished the procedure holds; Restart is refused while
  the unit is offline, and after it rejoins until its heartbeat reports
  its phases. A rejoined unit whose phase is still running is told to
  Hold, and Restart then resumes the batch. Abort ends a held batch
  Aborted; a lost phase's state is reported unknown. A unit whose steps
  are all done is only reported.
- **Bounds.** One input runs a fixed number of settle passes, each
  transition fires at most once per run, each phase gets at most a fixed
  number of commands per run, and every wait ends by a report, an
  acknowledgement, a deadline or the operator. So after Abort and the two
  timeouts every run is in a final state.

#### Wire contract

A unit serves each equipment phase on the request key
`unit/<node>/phase/<em>.<phase>` and publishes the phase's state on
`unit/<node>/phase/<em>.<phase>/state`, where `<node>` is the 8-byte node
id (the middleware `SenderId`) in lowercase hex. The engine's shell sends
each command with `Requester::request_with`, a timeout of the
acknowledgement deadline (which transports carry to the unit as
`RequestMeta::deadline_ms`) and `Target::Node` of the unit's node, so a
backend that can address nodes asks no one else; the key names the node
too, so key-routed backends reach the same unit. A unit's `HandlerError`
maps to the engine's acknowledgement errors (NotFound, InvalidRequest,
Unavailable, DeadlineExceeded; anything else is a transport error). Units
announce themselves in discovery as service kind `s88/unit` with the unit
id as instance and the unit class in TXT, which feeds the directory events
the engine sees as unit loss and return (not yet: Q28; the page binds units
to boards by their `sys/info` node id instead, and a board's port closing
is its loss).

Bodies are fixed binary, version 1, integers little-endian: a command is
the version, the command code, a 32-bit id, a count and that many 32-bit
arguments (only Start carries arguments); an acknowledgement is the
version, accepted or rejected, the phase state code and the id; a state
report is the version, the state code, the id of the last applied command,
a count and that many 32-bit result values (a Measure phase's reading).
A unit publishes a report on every state change and as a heartbeat. The
unit side of a command is a pure function: decode, check Start's arguments
against the phase's ranges (InvalidRequest otherwise), step the phase
state model and answer. Payloads serve the request keys through ABI 5
(`serve`, `on_request`, `node_id`; section "Serving requests"), and a
report naming a command's id still acknowledges it, for a unit that can
only publish.

#### Phase flows and the generated phase server

A unit's phase logic is written as flows. A flow whose entry is `phase
<em>.<phase> <state>` (an acting state, optionally `every N ms`) is that
phase state's body: it runs when the phase enters the state and, with a
period, again every period while the phase stays there. The action
`phase done` finishes the acting state, at once or after the body has run
a given number of times (a constant or a Start parameter); `phase report`
stores up to four result values (constants, pin readings, Start
parameters, the run count) for the phase's state reports. The flow check
(`state-table` `flow::check_flows_in`, with the unit's phases) requires a
phase of the unit, an acting state, one body flow per phase state, known
parameters, run counts only in the phase's own body and report pins that
are not outputs; the plant check requires each phase's `bodies` to name
flows whose entry is exactly that phase state.

For a unit with equipment phases the generator emits a phase server
(`web/src/blocks/phaseGen.ts`): at init it reads `node_id`, writes the
node's hex digits into each phase's keys, serves each request key and
publishes Idle; a request is decoded exactly as `wire::decode_command`,
Start's arguments are checked against the phase's ranges, and a bounded
switch generated from the phase state table answers accepted with the new
state or rejected with the current one, then enters the new state
(clearing the run count, logging it, publishing the report and running
its body; an acting state without a body is done at once). Done is a
pending flag that a bounded settle pass at the end of every export
applies through the same table, so bodies never call back into the state
machine. Reports go out on every state change, on `phase report` and
every second.

#### IR version 4 and migration

The saved document becomes a *plant*: `physical` (units, each with its
control modules, equipment modules and payload logic), `procedural`
(phase classes and equipment phases) and `recipes` (master recipes). A
unit's payload is exactly the version-3 model restricted to that unit, and
that is what the generator compiles. A version 1-3 payload migrates to a
plant of one unbound unit of class "Unit" with no equipment modules, no
phases and no recipes; its logic is kept as the unit's basic control, and
the unit's payload is the original model, so its generated code is
unchanged byte for byte. It is deliberately not wrapped in an "app" phase:
a phase runs only when started, so wrapping would change what an existing
payload does. The version-4 reader accepts every older file.

#### Requirements

- [x] Q1 The phase state model is a pure transition function over 11
  states, 6 commands and Done, exactly the table above (empty cells reject
  and keep the state); Abort is accepted wherever something is still
  happening; final states reset to Idle through Resetting; every state is
  reachable from Idle and returns to it; Done alone ends any acting state
  within three steps — `cargo test -p recipe-core phase`: "every_cell_of_the_command_matrix_matches_the_table", "acting_states_and_only_they_accept_done", "abort_is_accepted_wherever_something_is_still_happening", "final_states_reset_to_idle_through_resetting", "every_state_is_reachable_from_idle_and_every_state_reaches_idle", "done_alone_from_any_acting_state_ends_in_a_quiescent_state_within_three_steps".
- [x] Q2 States and commands have stable wire codes (0..10, 1..6) and
  names, mirrored by the web model and exposed to the page as the phase
  model — `cargo test -p recipe-core phase`: "codes_round_trip_and_unknown_codes_are_none"; `cargo test -p protocol-wasm recipes`: "the_phase_model_lists_states_commands_and_the_matrix"; `web/test/plant.test.ts`: "mirrors the Rust phase model's names"; `web/test/recipe.check.test.ts`: "exposes the phase state model matching the page's names".
- [x] Q3 Master recipes are checked by the rules above (identifiers unique
  ignoring case; known unit procedures and classes; every parameter given
  once and in range; known steps, non-empty sides, no repeats; a step in at
  most one transition per side; no cycle; limits; unused unit procedures
  warn) and compile to a bounded chart with initial steps, transition
  masks and a "done before" relation for concurrency — `cargo test -p recipe-core recipe`: "the_worked_example_has_no_issues_and_compiles_to_a_two_step_chain", "ids_must_be_identifiers_unique_ignoring_case", "class_rules_cover_names_parameter_count_and_ranges", "a_step_needs_a_known_unit_procedure_and_class", "arguments_name_class_parameters_once_cover_all_and_lie_in_range", "transitions_need_both_sides_known_steps_and_no_repeats", "a_step_ends_at_most_one_transition_and_starts_from_at_most_one", "cycles_are_errors_on_each_of_their_transitions", "a_convergence_waiting_on_its_own_successor_is_a_cycle", "parallel_divergence_and_convergence_compile_with_concurrency", "a_recipe_needs_steps_and_respects_its_limits", "an_unused_unit_procedure_is_only_a_warning", "compile_refuses_a_recipe_with_errors".
- [x] Q4 Allocation follows the rules above: candidates by presence, unit
  class, phase class and ranges; exclusive units found by a bounded
  backtracking search; ties by unit id, then module and phase name;
  concurrent steps never share a phase; failures name the procedure and
  each unit's reason, or contention — `cargo test -p recipe-core alloc`: "the_worked_example_binds_blink_to_the_led_unit_and_measure_to_the_sensor", "the_result_does_not_depend_on_the_order_units_are_listed_in", "an_offline_or_wrong_class_unit_is_rejected_with_its_reason", "a_unit_without_the_class_or_with_a_narrower_range_is_rejected", "two_procedures_cannot_share_one_unit", "the_search_backtracks_to_find_an_exclusive_assignment", "ties_go_to_the_smallest_unit_id_and_the_smallest_module_and_phase", "concurrent_steps_take_different_phases_and_sequential_ones_may_share", "too_many_units_is_refused".
- [x] Q5 The engine runs steps and transitions as above with
  level-triggered commands (at most one outstanding per phase), releases
  done phases with Reset, completes only when every phase is back to Idle,
  accepts a report naming a command's id as its acknowledgement, ignores
  stale reports, and moves the procedure by the phase state model
  (operator commands outside it are refused) — `cargo test -p recipe-core engine`: "the_worked_example_runs_blink_then_measure_and_releases_both_phases", "a_report_naming_the_command_acknowledges_it", "reports_older_than_the_last_applied_command_are_ignored", "operator_commands_follow_the_phase_table", "hold_holds_the_running_phase_and_restart_resumes_it", "stop_and_abort_end_the_run_in_stopped_and_aborted", "a_rejected_command_updates_the_known_state_and_is_retried".
- [x] Q6 Failures follow the policy above: resumable ones hold, unresumable
  ones abort, rejections only update the state, and a phase over its
  command budget aborts — `cargo test -p recipe-core engine`: "a_missing_acknowledgement_holds_the_recipe_and_makes_the_phase_unknown", "not_found_and_invalid_request_abort_while_unavailable_holds", "a_phase_that_holds_itself_holds_the_recipe_and_one_that_aborts_aborts_it", "a_rejected_command_updates_the_known_state_and_is_retried", "a_phase_that_keeps_rejecting_exhausts_its_budget_and_aborts".
- [x] Q7 Losing a unit with unfinished steps holds the batch, nothing is
  sent to it, Restart is refused while it is offline and until its
  heartbeat makes its phases known, a rejoined unit's running phase is
  held and Restart then completes the batch, Abort ends it Aborted; losing
  a unit whose steps are done is only reported — `cargo test -p recipe-core engine`: "losing_a_unit_with_unfinished_steps_holds_and_restart_waits_for_it", "losing_a_unit_whose_steps_are_done_is_only_reported"; `cargo test -p recipe-core sim`: "losing_the_led_unit_holds_the_batch_and_abort_ends_it_aborted", "a_lost_unit_that_comes_back_is_held_and_the_batch_restarts_to_complete".
- [x] Q8 Timeouts are deadlines: every command carries the acknowledgement
  timeout, which reaches the unit as `RequestMeta::deadline_ms`; a missed
  acknowledgement or an unsettled transient state makes the phase
  unreachable and holds the batch — `cargo test -p recipe-core engine`: "a_missing_acknowledgement_holds_the_recipe_and_makes_the_phase_unknown", "a_transient_state_that_never_settles_times_out"; `cargo test -p recipe-core sim`: "a_phase_stuck_holding_times_out_and_the_batch_is_held_with_it_unknown"; `cargo test --test recipe_wire`: "the_worked_example_runs_to_complete_over_request_with_and_pub_sub".
- [x] Q9 Termination: for 3000 random interleavings of operator commands,
  unit losses and returns and stuck phases on the worked example, followed
  by Abort, every run is Complete, Stopped, Aborted (or Idle, never
  started or reset) within the acknowledgement plus settle timeouts, no
  input overflows its effects, no command goes to a unit the engine was
  told is offline, and every ending and the hold path occur; without
  failures every ordering of unit speeds completes — `cargo test -p recipe-core sim`: "every_run_ends_complete_stopped_or_aborted_after_abort_and_two_timeouts", "without_failures_every_ordering_of_unit_speeds_completes".
- [x] Q10 The wire contract is as above: keys with the node in hex that
  parse back, version-1 command, acknowledgement and report bodies that
  round-trip and refuse malformed input, and a pure unit side that checks
  Start's arguments against the phase's ranges; over the middleware 0.5
  traits (memory backend) the engine's commands go out with
  `request_with`, a timeout and `Target::Node`, units answer through a
  `Handler`, reports come back over pub/sub, the worked example
  completes, a command addressed to another node fails and holds, and an
  out-of-range Start is InvalidRequest — `cargo test -p recipe-core wire`: "keys_name_the_node_in_hex_and_parse_back", "malformed_keys_and_identifiers_are_refused", "command_ack_and_report_bodies_round_trip", "malformed_bodies_are_refused", "serve_applies_the_table_and_checks_start_arguments_against_ranges"; `cargo test --test recipe_wire`: "the_worked_example_runs_to_complete_over_request_with_and_pub_sub", "a_command_addressed_to_another_node_fails_and_holds_the_batch", "a_start_outside_the_phase_range_is_an_invalid_request_that_aborts".
- [x] Q11 `recipe-core` is no_std with no heap, no `unsafe` and no
  recursion, and builds for `thumbv6m-none-eabi` — `scripts/check-features.sh` (the Q11 build of `recipe-core` and `state-table` for `thumbv6m-none-eabi`).
- [x] Q12 The plant document (IR version 4) splits the model into
  physical, procedural and recipes as above, with a strict shape and
  reference check naming the place (units, node ids, control and
  equipment modules, classes, phase ranges for every class parameter
  inside the class's, body flows of the same unit used once, recipes) and
  a JSON round trip that copies — `web/test/plant.test.ts`: "the worked example is a valid plant and round-trips through JSON as a copy", "rejects bad shapes and dangling references, naming the place", "each unit's payload is its own board, control modules, logic and machines", "lists allocation units with ranges in class parameter order", "a payload with no logic beyond its own still makes a plant of one unit".
- [x] Q13 Version 1-3 payloads and legacy Blocks exports migrate to a
  one-unit plant whose unit payload equals the original model and
  generates the same code byte for byte, also after saving and reading
  the plant — `web/test/plant.test.ts`: "migrates version-3 payloads to one unit whose payload generates the same code byte for byte", "migrates version-1 and -2 files and legacy Blocks exports through the version-3 reader".
- [x] Q14 The page reaches the rules through protocol-wasm: `checkRecipe`
  (plain-language messages by place), `allocateRecipe` (bindings, or per
  unit reasons), `simulateRecipe` (a timed trace against simulated units
  following a script of operator commands and unit losses) and
  `phaseModel` — `cargo test -p protocol-wasm recipes`: "the_worked_example_checks_clean_and_binds_each_step", "check_messages_name_the_step_and_the_rule", "allocation_failures_say_per_unit_why", "a_simulated_run_completes_and_a_hold_and_a_unit_loss_show_in_the_trace"; `web/test/recipe.check.test.ts`: "the worked example checks clean and allocates Blink to the LED unit, Measure to the sensor unit", "reports recipe errors in plain language, by place", "an allocation failure says, per unit, why it cannot host the procedure", "an unknown script kind throws".
- [x] Q15 The worked example "Blink then Measure" (classes Blink and
  Measure; a Pico 2 unit with an LED module and a second Pico 2 unit with an ADC
  module) allocates Blink to the LED unit and Measure to the sensor unit
  and runs to Complete with Measure started when Blink completes; a Hold
  mid-run is Held after the settle time, starts nothing new, and Restart
  completes the batch; losing the LED unit holds the batch, Restart is
  refused, and Abort ends it Aborted — `cargo test -p recipe-core sim`: "the_worked_example_runs_to_complete", "a_hold_mid_run_holds_blink_and_a_restart_finishes_the_batch", "losing_the_led_unit_holds_the_batch_and_abort_ends_it_aborted"; `web/test/recipe.check.test.ts`: "runs to Complete against simulated units: Blink first, Measure when Blink completes", "a Hold mid-run holds the batch until Restart, and losing a unit holds it until Abort ends it Aborted".
- [x] Q16 Physical and procedural editors: a Units view (unit list, unit
  class, node binding from `sys/info`), the Pins table as each unit's
  control-module table, equipment modules as a table grouping its rows,
  and a phase table per module (class, ranges, a body flow per acting
  state) with the phase state matrix shown read-only; the editor saves
  version 4. Checked here for the model under the views: saving version
  4 and loading version 1-3 saves, edits that keep units, modules,
  classes, parameters, phases, bodies and recipe steps consistent, a new
  body flow that checks clean, plain-language issues that agree with the
  plant check, binding to the reported node id, and switching units
  leaving every unit's code byte for byte as it was — `web/test/plantEdit.test.ts`: "saves version 4 and loads it back; version 1-3 saves load as a one-unit plant", "switching units keeps each unit's code byte for byte", "unit edits: add, rename (phases follow), bind, remove (with phases)", "module and phase edits carry names into phases and body flows", "class and parameter edits keep phases and recipe steps in step", "phases: add, ranges, bodies and a new body flow that checks clean", "issues name the place in plain words and agree with the plant check", "binds to the node id sys/info reports"; `web/test/phase.gen.test.ts`: "switches on the phase model's table" (the matrix the view shows). The views themselves are Q21.
- [x] Q17 Unit payload code generation exposes the phase API: a flow entry
  "phase <em>.<phase> enters <state>" and a "phase done" action, generated
  phase tables answering the wire contract (an ABI request export for
  payloads, or subscribe-and-report until it exists), heartbeat reports,
  and argument range checks, all checked against the phase state model —
  `cargo test -p state-table flow`: "a_blink_body_with_done_after_a_parameter_and_a_report_is_clean", "phase_entries_name_a_phase_of_the_unit_and_an_acting_state", "a_phase_state_has_one_body_flow", "phase_actions_name_a_phase_and_its_parameters_and_count_only_in_its_body", "a_report_carries_at_most_four_values"; `cargo test -p recipe-core phase`: "the_flow_checks_acting_states_are_these_acting_states_in_lower_case"; `cargo test -p protocol-wasm flows`: "a_phase_body_is_clean_and_phase_problems_read_plainly"; `web/test/phase.gen.test.ts`: "switches on the phase model's table", "leaves a unit without phases exactly as before", "generates a bounded command switch, serve per phase, reports and the heartbeat", "reports phase actions on unknown phases, parameters and run counts outside the body", "the worked example's units check clean against their phases", "compiles the payload-sim fixtures: the 77-cell matrix unit and the worked example's two units"; `web/test/plant.test.ts`: "rejects bad shapes and dangling references, naming the place"; `cargo test -p payload-sim --test phase`: "p1_every_cell_of_the_phase_model_matches_recipe_core" (all 77 cells, acknowledgements and reports byte-equal to `recipe_core::wire`), "p2_start_arguments_and_malformed_bodies_are_invalid_requests", "p3_blink_then_measure_runs_to_complete_on_the_generated_units", "p4_a_hold_mid_blink_holds_the_batch_and_restart_finishes_it", "p5_losing_the_led_unit_holds_restart_is_refused_and_abort_ends_aborted".
- [x] Q18 The master recipe is edited on the Flow canvas: steps as nodes
  naming a phase class and arguments, transitions as bars joining steps
  (parallel divergence and convergence), unit procedures as lanes, with
  `checkRecipe` issues on their nodes. The Recipe view (web
  `ui/recipeView.ts`, built from the Flows canvas and outline pieces) has
  an outline editor in run order for keyboards and phones, argument fields
  carrying the class's range, and one-click fixes from the check; its pure
  edits keep round 7's chart rules by construction (connecting extends a
  step's transition into a divergence or convergence and refuses a loop
  or a second transition on one side; no choice, Q20) —
  `web/test/recipe.edit.test.ts`: "adds a step at the class minimums below its lane, and it checks clean", "connect makes a transition, a parallel divergence and a convergence; never a loop or a choice", "detach and remove keep transitions non-empty", "renames carry to transitions; class changes keep arguments in range", "unit procedures: add, rename (steps follow), remove only when unused", "applies the check's fixes until the recipe is clean", "plant recipes: add, set, remove"; `web/test/recipe.view.test.ts` (jsdom): "draws a lane per unit procedure, a step per step and a bar per transition", "selects a step from the keyboard; arguments carry the class range and the check's issues, with a fix", "+ Step after a selected step makes a parallel divergence drawn with a double line", "the outline lists steps in run order and its menu connects, refusing a loop"; `cargo test -p protocol-wasm recipes`: "q18_issues_carry_one_click_fixes". The chart's look on a desktop and a phone is Q22.
- [x] Q19 Allocation and execution in the browser against simulated units:
  an allocation panel (per unit online in the simulator, whether its
  bound node is the board the Device tab sees, and what it runs or why it
  cannot), and recipe-core's engine (protocol-wasm `RecipeRun`) running
  the control recipe on the units' generated phase servers in the browser
  simulator (one session per unit on a `SimBus`, requests routed by the
  key's node id, `/state` reports fed back), with operator buttons (Start,
  Hold, Restart, Stop, Abort, Reset) enabled exactly where the phase model
  accepts them in the procedure's state, lose / find unit, live step and
  phase states, and the trace. The browser path reproduces payload-sim's
  p3-p5 — `web/test/recipe.run.test.ts`: "p3: Blink then Measure runs to Complete", "p4: a Hold mid-Blink holds the batch and Restart finishes it", "p5: losing the LED unit holds, Restart is refused, Abort ends Aborted", "are enabled exactly where the phase model accepts the command"; `web/test/recipe.view.test.ts` (jsdom): "lists per unit what it runs, or why it cannot", "runs the recipe on the simulated units to Complete, buttons following the phase model"; `cargo test -p protocol-wasm recipes::run`: "q19_start_sends_the_step_arguments_to_the_bound_phase_key", "foreign_reports_errors_and_unknown_units_are_ignored_lines", "nodes_must_match_units". Real boards as units are Q23.
- [ ] Q20 Selection (alternative) divergence: transitions with conditions
  on phase result values, keeping the termination argument.
- [x] Q21 The Units and Phases views (web `ui/plantViews.ts`) follow the
  grid rules of the Pins and States views: real tables of labelled
  controls, Ctrl + arrow keys between cells and Up / Down between rows in
  text cells, focus kept across re-renders, each row's problems under it
  (aria-describedby, aria-invalid), tables scrolling inside their own
  container; the unit picker drives the other views —
  `web/test/plant.view.test.ts` (jsdom): "is a table of labelled controls in its own scroller", "moves between cells with Ctrl + arrows and between rows with Up / Down in text cells", "keeps focus across a re-render and puts a row's problems under it", "the unit picker and Bind drive the plant", "tables of labelled controls per model, problems under their row, focus kept".
- [ ] Q22 Page layout and wiring of the plant views (Units, Phases,
  Recipe): no horizontal page scroll at 390 px, the canvas scrolling
  inside its own box, the Units / Phases / Recipe tabs counting their
  problems, Compile switching to Phases while there are any, and the
  Recipe chart, allocation panel and run panel readable on a desktop and
  a phone. Screenshot-checked only (round 8 `round8/steps8.mjs`, round 9
  `round9/steps9.mjs`: desktop 1280 px and phone 390 px, page width equal
  to the viewport in every step); jsdom has no layout.
- [x] Q23 Real boards as units: a unit bound to the board the Device tab
  is connected to (its `sys/info` node id, Q16) runs on that board when
  the board serves phases (`sys/info` capability bit, S12; otherwise the
  allocation row says in plain words that its firmware cannot serve
  phases and the unit runs in the simulator); the Device tab lists the
  plant's units bound to the board and uploads each one's compiled phase
  server through the signed upload, then starts it; the engine's commands
  go over Web Serial through a requester with SimBus's request shape
  (`device/requester.ts`: the device's `HandlerError` by name, no answer
  within the acknowledgement deadline `DeadlineExceeded`, lost once the
  port closes) and the board's `/state` publications feed the run after
  the reply that preceded them; `RecipeRunner` drives a `PlantNet`
  (`sim/net.ts`) mixing simulated and real units, a board's port closing
  is the unit's loss and its reopening (same node) its return. Checked
  against the fake serial device extended to run what it is sent and route
  served keys as M7 does: a mixed plant (pico-led on the "board",
  pico-sense simulated) reproduces payload-sim p3-p5 — `web/test/recipe.serial.test.ts`: "installs a unit's payload through the Device tab's upload; sys/info says the board serves phases", "answers like SimBus: the payload's reply or error by name, DeadlineExceeded, NotFound, Unavailable, lost once closed", "a board without the capability bit cannot serve phases, in plain words", "p3: Blink then Measure runs to Complete", "p4: a Hold mid-Blink holds the batch and Restart finishes it", "p5: pulling the board's cable holds, Restart is refused, Abort ends Aborted", "reopened on the same node tells the run it is found; another node is refused"; `web/test/recipe.view.test.ts` (jsdom): "runs a bound unit on a board that serves, and says why not on one that cannot"; `web/test/recipe.run.test.ts` (the simulated path through the same runner): "p3: Blink then Measure runs to Complete", "p4: a Hold mid-Blink holds the batch and Restart finishes it", "p5: losing the LED unit holds, Restart is refused, Abort ends Aborted". The page has one serial port, so at most one unit runs on a board at a time; two boards at once is Q28's discovery or a second port. On hardware: Q24-Q27.
- [ ] Q24 On hardware, flash and bind (one Pico 2 as the LED unit, the
  sensor unit simulated). (1) Build: `firmware-rp/build.sh rp2350
  --version <V>` with V above the board's current version (`mwctl --port
  /dev/serial/by-id/usb-middleware_rp-base_<ID>-if00 fw info`). (2) Flash:
  on a Pico 2 running A/B rp-base, `mwctl --port <that path> fw update
  firmware-rp/target/thumbv8m.main-none-eabihf/release/rp-base-rp2350-<V>-update.uf2
  [--key <KEYFILE>]` (it reboots, reopens the same path and confirms);
  on a blank one, hold BOOTSEL while plugging in and `picotool load
  --ignore-partitions -v rp-base-rp2350-<V>-factory.uf2`, then replug.
  (3) `mwctl --port <path> info` shows `node: <16 hex>` and `requests:
  routed to the payload (serve)`. (4) In the page (`web`, `npm run dev`,
  Chrome): Device tab, Connect, pick the Pico 2's port; Device info shows
  "Serves phases: yes". (5) Blocks tab, Examples, "Plant: Blink then
  Measure"; Units view, pico-led's row, "Bind to <node>": the node is the
  one `mwctl info` printed (Disconnect in the Device tab before using
  `mwctl` on the same port, and back). (6) Device tab, "Plant units on this
  board" lists pico-led; Upload pico-led's payload (unsigned on an
  unclaimed board after the confirmation, signed on a claimed one): it
  says "Installed and started pico-led" and the payload status is
  running; Recent publications show `unit/<node>/phase/LED.Blink/state`
  (the Idle report, then a heartbeat every second).
  (7) Bind pico-sense to the Pico 1 (RP2040) or any board without the
  bit instead, for the negative case: Recipe view, the allocation row says
  it "cannot serve phases" in plain words and the run keeps it simulated.
- [ ] Q25 On hardware, after Q24, run Blink then Measure to Complete: Blocks
  tab, Recipe view; the allocation row of pico-led reads "bound to <node>:
  the board on the Device tab (runs on the board)" and the run panel
  "Run (pico-led on the board)". Press Run, then Start: the Pico 2's LED
  (GPIO 25) toggles three times at 250 ms, the procedure goes Running ->
  Complete within about 2 s, Measure starts only after Blink completes
  (trace), the phases list ends "pico-led/LED.Blink: Idle" and
  "pico-sense/ADC.Measure: Idle — reported 2048, 4", and the Device tab's
  console shows `[log] phase LED.Blink: Running`, `Complete`,
  `Resetting`, `Idle`.
- [ ] Q26 On hardware, Hold and Restart: Run, Start, and press Hold during
  the first second (while the LED blinks): the procedure goes Holding ->
  Held, the LED stops toggling, nothing is sent to pico-sense; Restart:
  Restarting -> Running, the blinks finish, then Measure, then Complete
  (trace: Start, Hold, Restart, Reset to pico-led).
- [ ] Q27 On hardware, unplug mid-run: Run, Start, and pull the Pico 2's
  USB cable while the LED blinks: the Device tab shows disconnected,
  the trace says "unit pico-led left the network (resumable: hold)", the
  procedure goes Held; Restart is refused ("Restart refused: unit
  pico-led is offline"); Abort ends it Aborted; nothing more is sent to
  pico-led. Replug, Connect again: the requester reopens on the same node.
- [ ] Q28 Units announce themselves in discovery (`s88/unit`, unit id as
  instance, unit class in TXT) so allocation sees online units without a
  binding, and the page can drive several boards at once (a port per
  board). Firmware has no `s88/unit` announcement yet (rp-base has no
  discovery at all; esp-base's beacons would need the payload to name its
  unit).

### Colorlight 5A-75B (`gateware-5a75b/`, CL…)

A Colorlight 5A-75B v7.0 LED receiver card (Lattice LFE5U-25F, 24 288
LUT4, 56 block RAMs; two Broadcom B50612D Gigabit PHYs over RGMII; 4 MB
SDRAM; W25Q32 SPI flash) is a middleware node with **two independent
links**, one per Ethernet port, each its own IPv4 address. There is **no
soft CPU**: a minimal hardware UDP/ARP/ICMP endpoint
(`mw5a75b/net.py`) runs on each PHY (LiteEth's RGMII PHY; LiteEth's
MAC/IP stack is the `soc.py --net liteeth` alternative, too large to fit
next to the node), and the middleware is gateware — a frame core, a system
request responder, a bridge engine, and a WebAssembly core (image
installer, interpreter, import unit) whose exact semantics are a Rust
reference model. The `.wasm` is compiled on the host, by that model: the
board takes the compiled image (CL6).

Payloads configure **channel bridging**: `route_bridge` (ABI 6) fills a
hardware rule table and the board forwards matching publications from
one link to the other by itself; low-rate messages may still reach the
payload's `on_message` and `tick` (the slow path).

**Trust is unsigned**: uploads are checked with CRC-32 and SHA-256 in
hardware and the board reports itself unclaimed (`sys/trust/info`);
Ed25519 does not fit the 25F next to two Ethernet stacks.

Toolchain: `nix develop ./gateware-5a75b` (flake: yosys, nextpnr-ecp5,
Project Trellis, openFPGALoader, Verilator, Python with Migen, LiteX,
LiteEth, liteiclink and litex-boards 2026.08, cocotb, pytest).
`pytest gateware-5a75b/tests` runs every cocotb + Verilator test;
`python soc.py` builds the bitstream; `python blinky.py` builds the JTAG
bring-up design.

Facts that shape the design:

- One raw serial frame per UDP datagram (`middleware::udp`), port 7448:
  `[kind][id][key_len|status][key][payload][crc16 LE]`, CRC-16/CCITT-FALSE
  kept (the gateware checks it while the datagram streams in), at most
  1024 bytes and keys of at most 128.
- The two PHYs share one MDIO bus (P3/T2) and one reset (P5); the
  platform (`mw5a75b/platform.py`) gives each `eth` resource its data
  pins and adds a single `eth_mdio`. Autonegotiation needs no MDIO, so
  the bus is idle and the reset is not driven.
- LiteEth's system-side IPv4 checksum and ICMP FIFO closed timing at about
  60 MHz on the -6 part (litex-boards' Colorlight targets run there too),
  so the system clock is **50 MHz**; the node handles one byte per cycle,
  so a link forwards up to **400 Mbit/s**, not Gigabit line rate. The
  RGMII domains run at 125 MHz; the second port's transmit path was
  routing-bound on every placement seed, so its output gets one more
  register stage (`mw5a75b/rgmii.py`).
- The WASM compiler is **on the host**. A hardware loader (the model's
  one-pass compiler as an FSM) worked but was the largest unit, about
  7.5k LUTs of the 25F's 24k (2026-11-18, `soc.py --no-sha256` at 140%
  LUTs); the model compiles on the host instead (`mwctl` does it for a
  chip `ecp5`) and the gateware only installs the result, with bounds
  checks. The board does not accept a plain `.wasm`.
- Linear memory is **16 KiB** (block RAM). The WAT templates declare one
  64 KiB page and so load only with 1-byte pages (as `bridge.wat` and the
  golden vectors do); the Rust SDK examples place their data above
  16 KiB and need a byte-pages build with a smaller stack
  (`payloads/scripts/build-byte-pages.sh`).

Requirements:

- [x] CL1 UDP transport: a datagram is exactly `frame::encode_raw`'s
  bytes, decoded with `frame::decode`; `UdpTransport` (feature `udp`)
  implements `Requester` (fresh id per attempt, resend every 300 ms until
  the timeout, 2 s by default; stale answers discarded; remote errors not
  retried), `Publisher` and `Subscriber` (publications read during a
  request are queued, 64 at most, newest dropped); `Target::Node` other
  than the peer is refused; `mwctl --udp HOST[:PORT]` (default port 7448,
  bracketed IPv6) runs every device command but `reset` and `fw` over a
  `UdpLink`, retrying like the serial link — `udp::tests::cl1_*`,
  `udp::link::tests::cl1_*`; mwctl `udp::tests::cl1_*` (info, upload,
  start against the fake device over loopback UDP, a lost datagram
  resent, noise), `cli::tests::cl1_udp_replaces_the_port`;
  `scripts/check-features.sh` (`udp` is a host feature).
- [x] CL2 ABI 6 `route_bridge(src_link, key_ptr, key_len, dst_link) ->
  handle`, appended so ABI 1–5 are prefixes: links `0..8`, distinct
  (`InvalidArgument`), checked before the pointer pair (`OutOfBounds`)
  and the key (exact, or a segment prefix written `prefix/**`; malformed
  or under `sys` is `InvalidKey`); handles `16..32` shared with
  `route_stop`/`route_stat` (forwarded / dropped counts); identical rules
  de-duplicated, a full table of 16 `NoResources`; bridging never
  consumes (a subscription still sees the message); `publish` goes out on
  every link. wasm-host `Device::route_bridge` defaults to `Unsupported`
  (single-link boards); payload-sim is a fake two-port board (`!link`,
  `bridge…`/`link… tx` lines); `payloads/templates/bridge.wat`;
  board-pins `COLORLIGHT_5A75B` (`ecp5`: GPIO 0 LED, GPIO 1 button, no
  SPI); `sys/info` `Caps::BRIDGE` (bit 1), printed by mwctl —
  `wasm_abi::bridge::tests::cl2_*`, `wasm_abi::tests::*`;
  `wasm-host/tests/abi6.rs` `cl2_*`; `tools/payload-sim/tests/bridge.rs`;
  board-pins `boards::tests::cl2_the_5a75b_offers_its_led_and_button_only`;
  `loader::tests` (caps), mwctl `report::tests`.
- [x] CL3 `wasm-hdl-ref` (no_std, no heap) is the WASM core as Rust: a
  one-pass loader (type, import, function, table, memory, global,
  export, element, code, data sections) compiling every body into a
  32-bit internal code with resolved branch targets, keep and drop counts
  (`isa.rs`: the side table precomputed, no LEB decoding at run time), an
  interpreter with fuel, a 1024-slot value stack and 32 nested calls, and
  an import unit with `wasm-host`'s checks in `wasm-host`'s order. The
  subset is i32, `i64.const` into `i64.store`, `memory.copy`/`fill`,
  `call_indirect`; anything else is `Unsupported` at load. Every WAT
  template, the three generated phase payloads, the Rust SDK builds
  (echo, dimmer, blink, button) and an every-op module run through it
  and through wasmi with the same board calls, results and final memory;
  traps match by class; load errors by kind — `wasm-hdl-ref/tests/diff.rs`
  `cl3_*`, unit tests `cl3_*`; `scripts/check-features.sh` (builds for
  thumbv6m).
- [x] CL4 Golden vectors from the model (`wasm-hdl-ref/tests/vectors.rs`,
  checked in under `gateware-5a75b/tests/vectors/`, stale files fail the
  test): frames with their decoding, bridge-table operations, images the
  installer must refuse (`imgerr.json`), and per module its uploaded
  image (`blob`), what installing it builds, plus an event script (run
  on a core that installed the image) with the expected calls, results,
  globals, memory CRC and instruction count. The frame
  core (`mw5a75b/frame.py`: CRC-16 through a two-byte delay line, kind,
  id, key checked while streaming, body into a block-RAM buffer held
  until consumed; a CRC appender) decodes every frame vector and
  re-encodes every valid one byte for byte, with and without idle cycles
  and under back-pressure — `tests/test_frame.py`.
- [x] CL5 The bridge engine (`mw5a75b/bridge.py`): 16 rules, key bytes in
  one byte lane each of a 128 × 128-bit memory, matched against all rules
  in one pass while a key streams in (one matcher per link, one for
  installing, which also finds an identical rule); counters in RAM with
  queued accounting and back-pressure — every `bridge.json` operation
  answers as `BridgeTable` does — `tests/test_bridge.py`.
- [x] CL6 Upload and storage. The host compiles the `.wasm` with the
  reference model and uploads the result, an **image**
  (`wasm-hdl-ref/src/image.rs`: `Core::emit_image`, `Core::install`); the
  board installs it. (Until 2026-11-18 the `.wasm` itself was uploaded
  and compiled by a hardware loader, `mw5a75b/loader.py`, word for word
  as the model compiles; it was removed to fit the 25F — about 7.5k
  LUTs.) The image, little-endian: a 28-byte header (magic `MWI\x01`,
  code words, functions, table entries, globals, `page_log2`, data
  segments, initial and maximum memory bytes, the six runtime exports as
  function indices or `0xFFFF`), then the code words, the function table
  (7 bytes per entry, the core's 56-bit word), table 0, the globals and
  the data segments (offset, length, bytes; the non-zero runs of the
  initial memory), and nothing after. Validation moved with the
  compiler: the module's checks (imports against the ABI, export
  signatures, the subset, sizes, `LoadError` kinds) run on the host, and
  `mwctl --udp <ip> upload x.wasm` on a chip `ecp5` compiles before
  sending and refuses with the reason (a file that is not a module is
  sent as it is). The installer (`mw5a75b/installer.py`) reads the image
  once, never past its length, and refuses — as `Core::install` does,
  same checks in the same order, same kind — counts past the core's
  tables (`TooLarge`), memory past 16 KiB (`MemoryTooLarge`), a bad
  magic or page size, a maximum under the initial memory, an export or
  table 0 entry naming no function, a data segment outside the initial
  memory, a truncated image or trailing bytes (`Malformed`): a bad image
  cannot write outside the core's RAMs or configure the core past its
  limits. Code words and function entries are not checked (the model's
  compiler is trusted to produce them; the core traps a word or entry it
  cannot run — `BadCode`, stack and memory bounds — as for a gateware
  fault). Every vector's image installs to the model's state (code,
  function table, table 0, globals, exports, initial memory) and the
  script then runs as the model says; all `imgerr.json` images fail with
  the model's kind — `tests/test_system.py`;
  `wasm-hdl-ref` `image::tests::cl6_*` (round trip, segments, refusals),
  `tests/vectors.rs` (every vector's image round-trips); mwctl
  `ecp5::tests::cl6_*`. The upload path (`mw5a75b/upload.py`,
  `system.py`): `sys/loader/begin|chunk|commit` as `Loader::step` with the
  16 KiB capacity (resends acknowledged, out of order abandoned, length
  and CRC-32 checked; bodies parsed as `Command::parse`), the chunks
  written into the image RAM while a streaming CRC-32 and a one round per
  cycle SHA-256 core (`mw5a75b/sha256.py`, leave it out with
  `soc.py --no-sha256`) follow them; the commit installs, and a refused
  image answers `InvalidRequest`, logs `load refused: <error>` and puts
  the installed payload back from flash; `sys/payload/start|stop` and the
  status as the base firmware's dispatch has it. `upload.json` (from a
  model shell over `Command::parse` + `Loader::step`, installing with the
  reference model: 13 request sequences of images, 11 CRC-32/SHA-256
  check values) — `tests/test_upload.py` (the cores),
  `tests/test_node.py::test_cl6_upload_requests_follow_the_loader`
  (every case as frames on a link: each response code and the status
  after it, the `payload installed sha256 <digest>` log; the digest is
  the image's). Storage (`mw5a75b/flash.py`): two 16 KiB slots and a
  settings sector in the W25Q32 past 1 MiB, the inactive slot erased at
  begin and programmed after a successful commit, its header (magic
  last) with `seq + 1`; at reset the newest valid slot (CRC-32 checked)
  is installed and started — with a behavioural W25Q32
  (`tests/flashmodel.py`): reboot from flash, a second payload in the
  other slot, a torn header falling back to the first, erased flash
  booting Empty (`tests/test_node.py::test_cl8_full_node`). The slots,
  their headers and the `sys/*` keys are unchanged; only what a slot
  holds changed (an image, not a module). The real flash is exercised
  only on the board (CL9).
- [x] CL7 The WASM interpreter (`mw5a75b/wasm.py`) and the hardware import
  unit and runtime (`mw5a75b/imports.py`: `log`/`publish` as frames on
  every link with a peer, an 8-slot subscription table with matchers on
  the incoming keys, `set_tick`, LED and button, `node_id`, the bridge
  imports, `Unsupported` otherwise; `init`, `tick`, deliveries) reproduce
  every wasm vector: board-visible calls, results, globals, final memory
  CRC and executed instruction count — `tests/test_wasm.py` (interpreter
  with the import rules in the testbench), `tests/test_runtime.py`
  (interpreter, import unit and bridge table in gateware).
- [ ] CL8 The node and the SoC: each link answers `sys/info` (chip
  `ecp5`, firmware `0.1.0`, ABI 6, capacity 16 KiB, node id from the
  link-0 MAC, `Caps::BRIDGE`), `sys/trust/info` (unclaimed) and
  `NotFound` to the request's sender, learns its peer from every valid
  frame, and forwards a bridged publication to the other link's peer
  (dropped and counted while that link has no peer). The peer is the last
  unicast sender of a valid frame and is not authenticated: anyone on a
  link's network can become its peer and receive what is forwarded
  there, which matches an unclaimed board that accepts unsigned uploads;
  a configured, persisted peer belongs to `sys/net/addr` — simulated,
  `tests/test_node.py`. Each link's endpoint (`mw5a75b/net.py`): frames
  to the link's MAC or broadcast with a good FCS through a 2 KiB receive
  ring; UDP to 7448 on the link's IP to the node with the sender's
  address; ARP requests and ICMP echo answered; the node's datagrams
  through a 2 KiB transmit ring to the MAC of the last UDP/ICMP sender or
  the last ARP sender with that IP (broadcast and multicast IPs to the
  broadcast MAC); a unicast IP with no known MAC drops the datagram and
  sends a rate-limited ARP request instead (unicast never goes to the
  broadcast MAC, nothing blocks on ARP); frames from group source MACs are
  dropped and never learned, and the learned entries are as spoofable as
  ARP; no receive IPv4/UDP checksum checks, IP options or fragments — `tests/test_net.py` (frames on the PHY streams,
  and the node behind it answering `sys/info` over Ethernet). `soc.py`
  builds both endpoints (`--net liteeth`: LiteEth's stacks) around the
  node for `LFE5U-25F-6BG256C`: with `--no-sha256` it places at 20874/24288
  COMB (85%), 52/56 DP16KD, and meets 50 MHz (63.8) and both 125 MHz RGMII
  clocks (145.0 and 134.9) — gateware README "Fitting the 25F". Open:
  `sys/net/addr` (addresses persisted in flash; build-time defaults
  192.168.1.50 and 192.168.2.50 now), `sys/log`, `sys/payload/*`, and on
  the board (the FT4232H-56Q MiniModule, serial FT4YW8B7, never
  the KD240 carrier's FT4232H: `openFPGALoader -c ft4232 --ftdi-serial
  FT4YW8B7`): IDCODE 0x41111043, the blinky in SRAM, each port alone then
  both answering ARP, ping and `mwctl --udp <ip> info`, tx_delay tuned
  per port, the bitstream booting from flash. `gateware-5a75b/bringup.sh`
  runs these steps (`detect`, `blinky`, `sram PORT TXDELAY`, `net-check
  IP`, `upload IP`, `flash`) and fails unless the board answers as above;
  the one-port builds at 0, 1 and 2 ns meet 50 MHz and 125 MHz (port 0:
  62.9 / 129.1 MHz; port 1 with seed 2: 62.5 / 130.4 MHz, 96.4 MHz with
  seed 1), 69% COMB — gateware README "Bring-up builds".
- [ ] CL9 Bridging on the board: `bridge.wat` uploaded over port 0
  survives a power cycle; a publication on a bridged prefix sent to
  port 0 arrives on port 1 and an unbridged one does not, with the rule
  counters agreeing — open (needs CL6, CL8).

## Known limitations (0.3)

- **Publish and receive share one `&mut self`.** A transport that owns both directions of one radio cannot publish while a receive is pending. Callers serialise them or keep per-direction tasks behind channels. Split halves are deferred.
- **One borrowed subscriber at a time on single-stream transports.** Since 0.3 `Subscribe::Subscriber<'a>` may borrow the transport (serial C12, ESP-NOW N13, BLE advertising A13), so only one such view exists at once; independent concurrent subscriptions still need a multiplexing transport (Zenoh, gRPC bus) or the runtime filter slots. The GATT client (`BleClient`) does not implement `Subscribe` yet.
- **`SampleMeta.seq` is 8 bits** (documented on the field): it distinguishes repeats inside a dedup window, not order in a long stream; compare it with wrapping arithmetic.

Lifted in 0.3: owned keys (`KeyBuf<N>`, `KeyFilterBuf<N>`), runtime `Subscribe` on single-stream transports, and publisher identity on the gRPC bus (G8).
