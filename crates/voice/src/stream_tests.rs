// Adapted from Serein (https://github.com/ViceVerse-cz/Serein) at commit a0e72cc,
// file `crates/discord-voice/src/test_stream.rs` and the stream tests of `transport.rs`.
// Copyright (c) 2026 Serein contributors. Licensed under MIT OR Apache-2.0; RustCord's
// modifications are under the same terms. See crates/voice/NOTICE.md.
//! Device-free Go Live sender/viewer integration; no Discord connection or capture device.
use super::*;
use crate::{
    crypto::Encryption,
    screen::{AudioChunk, EncodedFrame, Settings, SourceId, Video},
    test_mls::Delivery,
    video_receive::Output,
};
use futures_util::SinkExt;
use std::sync::{
    OnceLock,
    atomic::{AtomicU32, AtomicU64},
};
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_tungstenite::WebSocketStream;

type TestSocket = WebSocketStream<TcpStream>;

async fn event(ws: &mut TestSocket, value: Value) {
    ws.send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn message(ws: &mut TestSocket) -> Message {
    loop {
        let message = ws.next().await.unwrap().unwrap();
        if let Message::Text(text) = &message {
            let value: Value = serde_json::from_str(text).unwrap();
            if value["op"] == 3 {
                event(ws, json!({"op":6,"d":{"t":value["d"]["t"]}})).await;
                continue;
            }
        }
        return message;
    }
}

async fn connect(
    listener: &TcpListener,
    delivery: &Delivery,
    user: u64,
    early: bool,
) -> (TestSocket, UdpSocket, SocketAddr, Vec<u8>, bool) {
    let (tcp, _) = listener.accept().await.unwrap();
    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
    let identify = message(&mut ws).await;
    let identify: Value = serde_json::from_str(identify.to_text().unwrap()).unwrap();
    assert_eq!(identify["op"], 0);
    assert_eq!(identify["d"]["user_id"], user.to_string());
    assert_eq!(identify["d"]["server_id"], "4");
    assert_eq!(identify["d"]["video"], true);
    assert_eq!(identify["d"]["max_dave_protocol_version"], 1);
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    event(&mut ws, json!({"op":8,"d":{"heartbeat_interval":5000}})).await;
    event(&mut ws, json!({"op":2,"d":{"ssrc":40+user,"ip":"127.0.0.1","port":udp.local_addr().unwrap().port(),"modes":[MODE],"streams":[{"ssrc":50+user}]}})).await;
    let mut probe = [0; 74];
    let (length, client) = udp.recv_from(&mut probe).await.unwrap();
    assert_eq!(length, 74);
    probe[..4].copy_from_slice(&[0, 2, 0, 70]);
    probe[8..17].copy_from_slice(b"127.0.0.1");
    probe[72..].copy_from_slice(&client.port().to_be_bytes());
    udp.send_to(&probe, client).await.unwrap();
    let selected = message(&mut ws).await;
    let selected: Value = serde_json::from_str(selected.to_text().unwrap()).unwrap();
    assert_eq!(selected["op"], 1);
    assert_eq!(selected["d"]["codecs"][0]["payload_type"], 120);
    let codecs = selected["d"]["codecs"].as_array().unwrap();
    let h264 = codecs.iter().find(|codec| codec["name"] == "H264").unwrap();
    assert_eq!(h264["payload_type"], 101);
    assert_eq!(h264["rtx_payload_type"], 102);
    assert_eq!(h264["encode"], user == 1);
    assert_eq!(h264["decode"], user == 2);
    ws.send(Message::Binary(
        [&[0, 1, 25], delivery.external.as_slice()].concat().into(),
    ))
    .await
    .unwrap();
    if early {
        // The sender's media, announced before the sender is.
        event(&mut ws, json!({"op":12,"d":{"user_id":"1","audio_ssrc":41,"video_ssrc":51,"rtx_ssrc":0,"streams":[{"type":"video","rid":"100","ssrc":51,"active":true}]}})).await;
    }
    event(&mut ws, json!({"op":11,"d":{"user_ids":["1","2"]}})).await;
    event(&mut ws, json!({"op":4,"d":{"mode":MODE,"secret_key":vec![7;32],"dave_protocol_version":1,"video_codec":"H264"}})).await;
    let mut soundshare = false;
    let package = loop {
        match message(&mut ws).await {
            Message::Binary(package) => break package.to_vec(),
            Message::Text(text) => {
                let value: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(value["op"], 5);
                soundshare |= value["d"]["speaking"] == 2;
            }
            other => panic!("Unexpected negotiation frame: {other:?}"),
        }
    };
    assert_eq!(package[0], 26);
    (ws, udp, client, package, soundshare)
}

fn credentials(user: u64) -> StreamCredentials {
    StreamCredentials {
        user,
        server: 4,
        session: Zeroizing::new("synthetic-session".into()),
        token: Zeroizing::new("synthetic-token".into()),
        agreed_plain: false,
    }
}

#[test]
fn stream_dave_group_follows_the_rtc_server() {
    assert_eq!(dave_group(4), Ok(3));
    assert!(dave_group(0).is_err() && dave_group(1).is_err());
    let codecs = stream_codecs(true, &[], false);
    assert_eq!(codecs.len(), 2);
    assert_eq!(codecs[1]["encode"], true);
    // A share NVIDIA's encoder can send as AV1 offers it first; watching never does.
    let codecs = stream_codecs(true, &[], true);
    assert_eq!((codecs[1]["name"].as_str(), codecs[1]["priority"].as_u64(), codecs[1]["payload_type"].as_u64()), (Some("AV1"), Some(1000), Some(105)));
    assert_eq!((codecs[2]["name"].as_str(), codecs[2]["priority"].as_u64()), (Some("H264"), Some(2000)));
    // Watching offers what's decoded here, best first, each on its own payload types.
    let codecs = stream_codecs(false, &[Codec::Av1, Codec::H264], true);
    let named: Vec<_> = codecs[1..].iter().map(|c| (c["name"].as_str().unwrap(), c["priority"].as_u64().unwrap(), c["payload_type"].as_u64().unwrap(), c["decode"] == true, c["encode"] == true)).collect();
    assert_eq!(named, [("AV1", 1000, 105, true, false), ("H264", 2000, 101, true, false)]);
    let pick = |name: &str, offered: &[Codec]| picked_codec(&json!({"video_codec":name}), offered).ok();
    assert_eq!(pick("AV1X", &[Codec::Av1]), Some(Codec::Av1));
    assert_eq!(pick("AV1", &[]), None);
    assert_eq!(pick("H265", &[Codec::Av1]), None);
    assert_eq!(pick("h264", &[]), Some(Codec::H264));
    assert!(picked_codec(&json!({}), &[Codec::Av1]).is_err());
}

/// A stream announced before its sender is known as a participant isn't lost.
#[test]
fn early_announcements_wait_for_their_sender() {
    let mut dave = Dave::new(1, None, 3).unwrap();
    let mut early = Early::default();
    early.keep(12, 9, json!({"video_ssrc":1}));
    early.keep(12, 9, json!({"video_ssrc":2}));
    early.keep(5, 9, json!({"ssrc":3}));
    early.keep(12, 8, json!({"video_ssrc":4}));
    assert!(early.joined(&dave).is_empty());
    dave.connect(&[9]).unwrap();
    assert_eq!(early.joined(&dave), [(12, 9, json!({"video_ssrc":2})), (5, 9, json!({"ssrc":3}))]);
    assert!(early.joined(&dave).is_empty());
    early.forget(8);
    dave.connect(&[8]).unwrap();
    assert!(early.joined(&dave).is_empty());
    // Bounded, whoever is announced.
    for user in 100..200 {
        early.keep(12, user, json!({}));
    }
    assert_eq!(early.0.len(), 2 * crate::video_receive::MAX_SOURCES);
}

/// Video that played, keeps arriving and makes no picture even after starting over ends the
/// connection, so the application opens the stream again.
#[test]
fn a_stream_that_stays_broken_is_opened_again() {
    let (decoder, _lost) = spawn_decoder(crate::video_receive::Output::new(|| {})).unwrap();
    let mut receivers = Receivers::default();
    receivers.announce(7, 700).unwrap();
    let mut now = Instant::now();
    let mut watch = VideoWatch::new(now);
    let mut run = |watch: &mut VideoWatch, receivers: &mut Receivers, seconds, pictures, packets| {
        assert!(receivers.accept(7, true) || !receivers.awaiting());
        watched(watch, receivers, &decoder, &mut now, seconds, pictures, packets);
    };
    run(&mut watch, &mut receivers, 20, 0, 300);
    assert!(!watch.lost(), "no picture yet: the application's call");
    run(&mut watch, &mut receivers, 5, 30, 300);
    run(&mut watch, &mut receivers, 5, 0, 300);
    assert!(!watch.lost(), "it starts over first");
    run(&mut watch, &mut receivers, 10, 0, 300);
    assert!(watch.lost());
    // Playing again, then paused: nothing arrives, and nothing is wrong.
    run(&mut watch, &mut receivers, 5, 30, 300);
    run(&mut watch, &mut receivers, 60, 0, 0);
    assert!(!watch.lost());
}

#[test]
fn stream_wants_follow_primary_sources_only() {
    let mut receivers = Receivers::default();
    receivers.announce(1, 51).unwrap();
    receivers.announce_rtx(51, 52).unwrap();
    receivers.announce(1, 53).unwrap();
    assert_eq!(stream_sink_wants(&receivers)["d"], json!({"any":100,"51":100,"53":100}));
    receivers.retain_user_sources(1, &[53]);
    assert_eq!(stream_sink_wants(&receivers)["d"], json!({"any":100,"53":100}));
}

/// The viewer's video for `seconds`, looked at 50 times a second as in `run_stream`:
/// `pictures` and `packets` come each second. Says when a keyframe was asked for and
/// whether the video counted as stalled at the end.
fn watched(
    watch: &mut VideoWatch,
    receivers: &mut Receivers,
    decoder: &DecoderQueue,
    now: &mut Instant,
    seconds: u32,
    pictures: u32,
    packets: u32,
) -> (Vec<u32>, bool) {
    let (mut asked, mut stalled) = (Vec::new(), false);
    for tick in 0..seconds * 50 {
        *now += Duration::from_millis(20);
        let come = |each_second: u32| (tick + 1) * each_second / 50 - tick * each_second / 50;
        (0..come(packets)).for_each(|_| watch.packet(*now));
        decoder.counters.pictures.fetch_add(come(pictures).into(), Ordering::Relaxed);
        stalled = watch.tick(receivers, decoder, *now);
        if !receivers.take_keyframe_requests(now.into_std()).is_empty() {
            asked.push(tick / 50);
        }
    }
    (asked, stalled)
}

#[test]
fn a_frozen_stream_comes_back_and_a_still_one_is_left_alone() {
    let (decoder, _lost) = spawn_decoder(crate::video_receive::Output::new(|| {})).unwrap();
    let mut receivers = Receivers::default();
    receivers.announce(7, 700).unwrap();
    assert!(receivers.accept(7, true));
    let mut now = Instant::now();
    let mut watch = VideoWatch::new(now);
    let mut run = |receivers: &mut Receivers, seconds, pictures, packets| {
        watched(&mut watch, receivers, &decoder, &mut now, seconds, pictures, packets)
    };
    assert_eq!(run(&mut receivers, 60, 30, 300), (vec![], false));
    // A still picture (phones send nothing for one): asked about less and less.
    let (asked, stalled) = run(&mut receivers, 120, 0, 0);
    assert!(!stalled && asked.len() <= 6 && asked[0] >= 2, "{asked:?}");
    // One keyframe answers each request: that is how it is with a still picture.
    assert_eq!(run(&mut receivers, 5, 30, 300), (vec![], false));
    // It moved again since: when nothing comes now, RustCord asks as soon as the first time.
    let (asked, stalled) = run(&mut receivers, 5, 0, 0);
    assert!(!stalled && asked.first().is_some_and(|second| (2..=3).contains(second)), "{asked:?}");
    assert_eq!(run(&mut receivers, 5, 30, 300), (vec![], false));
    // Packets that make no picture: something is wrong here, so RustCord asks within two
    // seconds and starts over after four, as opening the stream again would.
    let (asked, stalled) = run(&mut receivers, 3, 0, 300);
    assert!(stalled && asked[0] == 1, "{asked:?}");
    assert!(!receivers.awaiting());
    let (asked, stalled) = run(&mut receivers, 2, 0, 300);
    assert!(stalled && !asked.is_empty() && receivers.awaiting(), "{asked:?}");
    // Its keyframe ends that.
    assert!(receivers.accept(7, true));
    assert_eq!(run(&mut receivers, 10, 30, 300), (vec![], false));
}

#[test]
fn a_large_picture_may_take_its_time() {
    let (decoder, _lost) = spawn_decoder(crate::video_receive::Output::new(|| {})).unwrap();
    let mut receivers = Receivers::default();
    receivers.announce(7, 700).unwrap();
    assert!(receivers.accept(7, true) && !receivers.arriving());
    let mut now = Instant::now();
    let mut watch = VideoWatch::new(now);
    // The first part of a keyframe; the rest comes slowly, but all of it.
    assert!(receivers.push(700, 1, 90, false, &[0x7c, 0x85, 1]).is_none());
    assert!(receivers.arriving());
    let (asked, stalled) = watched(&mut watch, &mut receivers, &decoder, &mut now, 9, 0, 300);
    assert!(stalled && asked.is_empty() && !receivers.awaiting(), "{asked:?}");
    // Not forever.
    let (asked, _) = watched(&mut watch, &mut receivers, &decoder, &mut now, 3, 0, 300);
    assert!(!asked.is_empty() && receivers.awaiting(), "{asked:?}");
    // Nor when a part of it is missing.
    assert!(receivers.push(700, 9, 180, false, &[0x7c, 0x85, 1]).is_none());
    assert!(receivers.push(700, 11, 180, false, &[0x7c, 0x05, 1]).is_none());
    std::thread::sleep(Duration::from_millis(2));
    assert!(!receivers.arriving());
}

#[tokio::test]
async fn local_stream_sender_and_viewer_deliver_audio_and_video() {
    timeout(Duration::from_secs(20), exchange(false))
        .await
        .expect("Synthetic Go Live exchange timed out");
}

/// The same when the stream is announced to the viewer before the streamer is.
#[tokio::test]
async fn a_stream_announced_before_its_streamer_is_watched() {
    timeout(Duration::from_secs(20), exchange(true))
        .await
        .expect("Synthetic Go Live exchange timed out");
}

async fn exchange(early: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let (frames_tx, frames) = tokio::sync::mpsc::channel(3);
    let (audio_tx, audio) = tokio::sync::mpsc::channel(4);
    let ready = Arc::new(AtomicBool::new(false));
    let keyframe = Arc::new(AtomicBool::new(true));
    let epoch = Arc::new(AtomicU64::new(0));
    let video = Video {
        settings: Settings {
            source: SourceId::Display(1),
            width: 320,
            height: 240,
            fps: 30,
            cursor: false,
            audio: true,
            follow: false,
        },
        frames,
        ready: ready.clone(),
        keyframe: keyframe.clone(),
        bitrate: Arc::new(AtomicU32::new(4_000_000)),
        av1: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        audio: Some(audio),
        audio_epoch: epoch.clone(),
        failure: Arc::new(OnceLock::new()),
        stats: Arc::default(),
    };
    let sender_url = url.clone();
    let (sender_status, mut sender_statuses) = tokio::sync::mpsc::unbounded_channel();
    let (swap, swaps) = tokio::sync::mpsc::unbounded_channel();
    let sender = tokio::spawn(async move {
        run_stream(
            credentials(1),
            Identity::generate(),
            Some(video),
            Some(swaps),
            None,
            None,
            move |status| {
                let _ = sender_status.send(status);
            },
            sender_url,
            true,
        )
        .await
    });
    let delivery = Delivery::new();
    let (mut send_ws, send_udp, send_addr, _, mut soundshare) =
        connect(&listener, &delivery, 1, false).await;
    let (playback_tx, playback_rx) = std::sync::mpsc::sync_channel(8);
    let sink = Output::new(|| {});
    let viewer_sink = sink.clone();
    let (viewer_status, mut viewer_statuses) = tokio::sync::mpsc::unbounded_channel();
    let viewer = tokio::spawn(async move {
        run_stream(
            credentials(2),
            Identity::generate(),
            None,
            None,
            Some(viewer_sink),
            Some(playback_tx),
            move |status| {
                let _ = viewer_status.send(status);
            },
            url,
            true,
        )
        .await
    });
    let (mut view_ws, view_udp, view_addr, package, _) = connect(&listener, &delivery, 2, early).await;
    // An external MLS Add needs only the existing group ID and epoch; both clients
    // negotiate their actual commit/welcome rather than receiving precomputed media keys.
    let mut group = Dave::new(1, Some(2), 3).unwrap();
    group
        .session
        .set_external_sender(&delivery.external)
        .unwrap();
    let proposal = delivery.add_proposal(&group, &package);
    send_ws
        .send(Message::Binary(
            [&[0, 2, 27], proposal.as_slice()].concat().into(),
        ))
        .await
        .unwrap();
    let committed = message(&mut send_ws).await.into_data();
    let (commit, welcome) = Delivery::split(&committed);
    send_ws
        .send(Message::Binary(
            [&[0, 3, 29, 0, 0], commit.as_slice()].concat().into(),
        ))
        .await
        .unwrap();
    view_ws
        .send(Message::Binary(
            [&[0, 3, 30, 0, 0], welcome.as_slice()].concat().into(),
        ))
        .await
        .unwrap();
    // Subscribe before the sender announces its video source.
    let receiver = message(&mut view_ws).await;
    let receiver: Value = serde_json::from_str(receiver.to_text().unwrap()).unwrap();
    assert_eq!(
        receiver,
        json!({"op":12,"d":{"audio_ssrc":42,"video_ssrc":0,"rtx_ssrc":0,"streams":[]}})
    );
    let subscription = message(&mut view_ws).await;
    let subscription: Value = serde_json::from_str(subscription.to_text().unwrap()).unwrap();
    assert_eq!(subscription, if early { json!({"op":15,"d":{"any":100,"51":100}}) } else { json!({"op":15,"d":{"any":100}}) });
    loop {
        let announcement = message(&mut send_ws).await;
        let mut value: Value = serde_json::from_str(announcement.to_text().unwrap()).unwrap();
        if value["op"] == 5 {
            assert_eq!(value["d"]["speaking"], 2);
            soundshare = true;
        } else {
            assert_eq!(value["op"], 12);
            assert!(
                soundshare,
                "Soundshare must be announced before media capture starts"
            );
            assert_eq!(value["d"]["audio_ssrc"], 41);
            assert_eq!(value["d"]["video_ssrc"], 51);
            assert_eq!(value["d"]["streams"][0]["max_resolution"]["width"], 320);
            value["d"]["user_id"] = json!("1");
            if !early {
                event(&mut view_ws, value).await;
            }
            break;
        }
    }
    // Forward video only once the viewer explicitly requests the announced source.
    if !early {
        let subscription = message(&mut view_ws).await;
        let subscription: Value = serde_json::from_str(subscription.to_text().unwrap()).unwrap();
        assert_eq!(subscription, json!({"op":15,"d":{"any":100,"51":100}}));
    }
    // An SFU probe has authenticated transport timing, but no valid DAVE media.
    // Exercise the actual UDP -> extension -> feedback path without admitting it
    // to media reconstruction or the primary source's reception report.
    let probe_header = [0x90, 96, 0, 1, 0, 0, 0, 0, 0, 0, 0, 51, 0xbe, 0xde, 0, 1];
    let probe = {
        use chacha20poly1305::{
            KeyInit, XChaCha20Poly1305, XNonce,
            aead::{Aead, Payload},
        };
        let nonce = [0x74; 24];
        let mut wire = probe_header.to_vec();
        let mut actual_nonce = [0; 24];
        actual_nonce[..4].copy_from_slice(&nonce[..4]);
        wire.extend(
            XChaCha20Poly1305::new((&[7; 32]).into())
                .encrypt(
                    XNonce::from_slice(&actual_nonce),
                    Payload {
                        msg: &[0x51, 0xff, 0xfe, 0, 0xde, 0xad],
                        aad: &probe_header,
                    },
                )
                .unwrap(),
        );
        wire.extend_from_slice(&nonce[..4]);
        wire
    };
    view_udp.send_to(&probe, view_addr).await.unwrap();
    // Sender-only sessions must keep receiving authenticated RTCP feedback after
    // discovery. An unrelated media SSRC must not force a keyframe from RustCord's encoder.
    assert!(ready.load(Ordering::Acquire));
    keyframe.store(false, Ordering::Release);
    let mut feedback = Encryption::new(&[7; 32]);
    for (media, expected, deadline) in [(52, false, 40), (51, true, 1000)] {
        let (header, body) = pli(42, media);
        send_udp
            .send_to(&feedback.seal_rtcp(&header, &body).unwrap(), send_addr)
            .await
            .unwrap();
        let requested = timeout(Duration::from_millis(deadline), async {
            let mut poll = tokio::time::interval(Duration::from_millis(2));
            while !keyframe.load(Ordering::Acquire) {
                poll.tick().await;
            }
        })
        .await;
        assert_eq!(requested.is_ok(), expected, "PLI media SSRC {media}");
    }
    // A receive-only stream must maintain UDP even without outgoing media or
    // keyframe requests. Echo native pong packets before verifying media below.
    let mut ping = [0; MAX_PACKET + 1];
    let mut ping_sequence = 0u32;
    let mut reception_reports = 0;
    let mut transport_reports = 0;
    timeout(Duration::from_secs(8), async {
        while ping_sequence < 2 || transport_reports == 0 {
            tokio::select! {
                result = view_udp.recv_from(&mut ping) => {
                    let (length, address) = result.unwrap();
                    assert_eq!(address, view_addr);
                    if length != 8 {
                        let control = Encryption::new(&[7; 32]).open_rtcp(&ping[..length]).expect("Authenticated viewer control");
                        if control[1] == 201 {
                            reception_reports += 1;
                            assert_eq!(&control[..4], &[0x80, 201, 0, 1]);
                            assert_eq!(&control[4..8], &42u32.to_be_bytes());
                        }
                        if control[..2] == [0x8f, 205] {
                            transport_reports += 1;
                            assert_eq!(&control[4..8], &42u32.to_be_bytes());
                            assert_eq!(&control[8..16], &[0, 0, 0, 0, 0xff, 0xfe, 0, 1]);
                            assert_eq!(&control[20..22], &[0xd0, 0]);
                            assert!(length <= 1200);
                        }
                        continue;
                    }
                    assert_eq!(&ping[..4], &[0x13, 0x37, 0xca, 0xfe]);
                    ping_sequence += 1;
                    assert_eq!(&ping[4..8], &ping_sequence.to_le_bytes());
                    ping[..4].copy_from_slice(&[0x13, 0x37, 0xf0, 0x0d]);
                    view_udp.send_to(&ping[..8], view_addr).await.unwrap();
                }
                _ = message(&mut send_ws) => {},
                _ = message(&mut view_ws) => {},
            }
        }
    })
    .await
    .expect("Idle viewer stopped maintaining UDP");
    assert!(
        reception_reports > 0,
        "viewer sent no authenticated reception reports"
    );
    let mut encoder = openh264::encoder::Encoder::with_api_config(
        openh264::OpenH264API::from_source(),
        openh264::encoder::EncoderConfig::new(),
    )
    .unwrap();
    let source = openh264::formats::YUVBuffer::new(320, 240);
    let mut encoded = Vec::new();
    encoder.encode(&source).unwrap().write_vec(&mut encoded);
    assert!(crate::video_codec::is_keyframe(&encoded));
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let transport = Encryption::new(&[7; 32]);
    let mut packet = [0; MAX_PACKET + 1];
    let mut timestamp = 0;
    let mut heard = false;
    let mut audio_packets = 0;
    let mut video_packets = 0;
    let mut previous_audio: Option<(u16, u32)> = None;
    let mut clock_reports = Vec::new();
    loop {
        tokio::select! {
            _ = tick.tick() => {
                assert!(ready.load(Ordering::Acquire));
                let samples = (0..STREAM_AUDIO_FRAME).map(|i| ((i / 2) as f32 * if i % 2 == 0 { 0.06 } else { 0.1 }).sin() * 0.3).collect();
                let _ = audio_tx.try_send(AudioChunk { samples, epoch: epoch.load(Ordering::Acquire) });
                let _ = frames_tx.try_send(EncodedFrame { data: encoded.clone(), timestamp, captured: std::time::Instant::now(), keyframe: true, av1: false });
                timestamp += 1800;
                while let Ok(frame) = playback_rx.try_recv() {
                    heard |= frame.samples.as_flattened().iter().any(|sample| sample.abs() > 0.01);
                }
                if heard && sink.latest().is_some() && audio_packets >= 3 && [41, 51].iter().all(|ssrc| clock_reports.contains(ssrc)) {
                    break;
                }
            }
            result = send_udp.recv_from(&mut packet) => {
                let (length, address) = result.unwrap();
                assert_eq!(address, send_addr);
                if length == 8 {
                    assert_eq!(&packet[..4], &[0x13, 0x37, 0xca, 0xfe]);
                    continue;
                }
                if packet[1] == 200 {
                    // What time it was at one point of the sound, or of the picture.
                    let report = transport.open_rtcp(&packet[..length]).expect("Authenticated clock report");
                    assert_eq!((report.len(), &report[..4]), (28, &[0x80, 200, 0, 6][..]));
                    clock_reports.push(u32::from_be_bytes(report[4..8].try_into().unwrap()));
                    view_udp.send_to(&packet[..length], view_addr).await.unwrap();
                    continue;
                }
                let rtp = transport.open(&packet[..length]).expect("Authenticated RTP");
                match rtp.payload_type {
                    120 => {
                        assert_eq!(rtp.ssrc, 41);
                        assert_eq!(packet[0] & 0x10, 0x10);
                        assert_eq!(&packet[12..16], &[0xbe, 0xde, 0, 1]);
                        if let Some((sequence, timestamp)) = previous_audio {
                            assert_eq!(rtp.sequence, sequence.wrapping_add(1));
                            let elapsed = rtp.timestamp.wrapping_sub(timestamp);
                            assert!(elapsed > 0 && elapsed.is_multiple_of(960));
                        }
                        previous_audio = Some((rtp.sequence, rtp.timestamp));
                        audio_packets += 1;
                    }
                    101 => {
                        assert_eq!(rtp.ssrc, 51);
                        video_packets += 1;
                    }
                    other => panic!("Unexpected RTP payload type: {other}"),
                }
                view_udp.send_to(&packet[..length], view_addr).await.unwrap();
            }
            _ = message(&mut send_ws) => {},
            _ = message(&mut view_ws) => {},
        }
    }
    assert!(audio_packets > 0 && video_packets > 0);
    let picture = sink.latest().unwrap();
    assert_eq!(
        (picture.width, picture.height, picture.bytes.len()),
        (320, 240, 320 * 240 * 4)
    );
    // Changing what's shared mid-stream (another source, quality or audio): the
    // replacement is announced with its own size and rate, and only it may send.
    let (_second_tx, second_frames) = tokio::sync::mpsc::channel(3);
    let second_ready = Arc::new(AtomicBool::new(false));
    swap.send(Video {
        settings: Settings {
            source: SourceId::Display(2),
            width: 640,
            height: 360,
            fps: 120,
            cursor: false,
            audio: false,
            follow: false,
        },
        frames: second_frames,
        ready: second_ready.clone(),
        keyframe: Arc::new(AtomicBool::new(false)),
        bitrate: Arc::new(AtomicU32::new(4_000_000)),
        av1: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        audio: None,
        audio_epoch: Arc::new(AtomicU64::new(0)),
        failure: Arc::new(OnceLock::new()),
        stats: Arc::default(),
    })
    .unwrap();
    drop(frames_tx);
    let reannounced = timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Text(text) = message(&mut send_ws).await {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["op"] == 12 {
                    return value;
                }
            }
        }
    })
    .await
    .expect("The replacement share was not announced");
    assert_eq!(reannounced["d"]["video_ssrc"], 51);
    assert_eq!(reannounced["d"]["streams"][0]["max_resolution"]["width"], 640);
    assert_eq!(reannounced["d"]["streams"][0]["max_framerate"], 120);
    timeout(Duration::from_secs(1), async {
        while !second_ready.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("The replacement share never became ready");
    assert!(!ready.load(Ordering::Acquire), "the replaced share must not send");
    assert!(!sender.is_finished());
    // Discord restarting the stream's server (4015) is resumed on a new socket, as a
    // call's is: the share keeps going instead of ending.
    let restart = tokio_tungstenite::tungstenite::protocol::CloseFrame { code: 4015.into(), reason: "synthetic server restart".into() };
    send_ws.send(Message::Close(Some(restart))).await.unwrap();
    drop(send_ws);
    let (tcp, _) = timeout(Duration::from_secs(5), listener.accept()).await.expect("The sender did not reconnect").unwrap();
    let mut send_ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
    let resume: Value = serde_json::from_str(message(&mut send_ws).await.to_text().unwrap()).unwrap();
    assert_eq!(resume["op"], 7);
    assert_eq!(resume["d"]["server_id"], "4");
    assert_eq!(resume["d"]["session_id"], "synthetic-session");
    assert_eq!(resume["d"]["token"], "synthetic-token");
    event(&mut send_ws, json!({"op":8,"d":{"heartbeat_interval":5000}})).await;
    event(&mut send_ws, json!({"op":9,"d":null})).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!sender.is_finished(), "the resumed share must keep going");
    // A voice-range close (the stream ended on Discord's side) is final.
    for ws in [&mut send_ws, &mut view_ws] {
        let ended = tokio_tungstenite::tungstenite::protocol::CloseFrame { code: 4022.into(), reason: "synthetic end".into() };
        ws.send(Message::Close(Some(ended))).await.unwrap();
    }
    assert_eq!(
        sender.await.unwrap(),
        Err("Discord stream connection closed")
    );
    assert_eq!(
        viewer.await.unwrap(),
        Err("Discord stream connection closed")
    );
    // Both reached readiness and reported heartbeat round trips.
    let collect = |statuses: &mut tokio::sync::mpsc::UnboundedReceiver<StreamStatus>| {
        let mut seen = Vec::new();
        while let Ok(status) = statuses.try_recv() {
            seen.push(status);
        }
        seen
    };
    for seen in [collect(&mut sender_statuses), collect(&mut viewer_statuses)] {
        assert_eq!(seen[0], StreamStatus::Connecting);
        assert!(seen.contains(&StreamStatus::Ready), "{seen:?}");
    }
}

/// Sound left waiting by a hiccup catches up instead of staying late until the share ends;
/// sound that is on time goes out sample for sample.
#[test]
fn shared_sound_that_fell_behind_catches_up() {
    let play = |left: usize| {
        let mut audio = share_encoder(true).unwrap().unwrap();
        let mut at = 0u32;
        let mut more = |audio: &mut StreamAudio, samples: usize| {
            for _ in 0..samples / 2 {
                let value = (at as f32 * 0.02).sin() * 0.5;
                audio.pending.extend([value, -value]);
                at += 1;
            }
        };
        more(&mut audio, left);
        let mut out = Vec::new();
        let mut ages = Vec::new();
        for _ in 0..50 * 20 {
            more(&mut audio, STREAM_AUDIO_FRAME);
            out.extend(audio.frame().expect("a whole frame waits"));
            ages.push(audio.age);
        }
        (out, ages)
    };
    let (on_time, ages) = play(0);
    for (i, pair) in on_time.as_chunks::<2>().0.iter().enumerate() {
        let value = (i as f32 * 0.02).sin() * 0.5;
        assert_eq!(*pair, [value, -value]);
    }
    assert!(ages.iter().all(|age| *age == Duration::from_millis(20)));
    // 60 ms behind: a second of watching, then 5 ms closer every second.
    let (late, ages) = play(STREAM_AUDIO_FRAME * 3);
    assert_eq!(ages[0], Duration::from_millis(80));
    assert_eq!(ages[49], Duration::from_millis(80), "not before it was watched for a second");
    assert!(*ages.last().unwrap() <= Duration::from_millis(31), "{:?}", ages.last());
    // No sample is dropped or repeated on the way: the wave never jumps.
    let worst = late.as_chunks::<2>().0.windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0, f32::max);
    assert!(worst < 0.0125, "{worst}");
}

/// Another application shared: what still waits from the one before isn't heard any more.
#[test]
fn sound_of_the_last_source_is_left_behind() {
    let (send, mut source) = tokio::sync::mpsc::channel(8);
    let mut audio = share_encoder(true).unwrap().unwrap();
    let chunk = |epoch: u64, level: f32| crate::screen::AudioChunk { epoch, samples: vec![level; STREAM_AUDIO_FRAME].into() };
    for _ in 0..3 {
        send.try_send(chunk(0, 0.25)).unwrap();
    }
    assert_eq!(audio.next(&mut source, 0, true, Instant::now()), Some([0.25; STREAM_AUDIO_FRAME]));
    audio.catching_up = true;
    send.try_send(chunk(0, 0.25)).unwrap();
    assert_eq!(audio.next(&mut source, 1, true, Instant::now()), None, "all of it from the last one");
    assert!(!audio.catching_up);
    send.try_send(chunk(1, 0.5)).unwrap();
    assert_eq!(audio.next(&mut source, 1, true, Instant::now()), Some([0.5; STREAM_AUDIO_FRAME]));
}

#[tokio::test]
async fn capture_failure_ends_the_stream_with_its_reason() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let (frames_tx, frames) = tokio::sync::mpsc::channel(3);
    let failure = Arc::new(OnceLock::new());
    let video = Video {
        settings: Settings {
            source: SourceId::Window(1),
            width: 320,
            height: 240,
            fps: 30,
            cursor: false,
            audio: false,
            follow: false,
        },
        frames,
        ready: Arc::new(AtomicBool::new(false)),
        keyframe: Arc::new(AtomicBool::new(true)),
        bitrate: Arc::new(AtomicU32::new(4_000_000)),
        av1: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        audio: None,
        audio_epoch: Arc::new(AtomicU64::new(0)),
        failure: failure.clone(),
        stats: Arc::default(),
    };
    let sender = tokio::spawn(run_stream(
        credentials(1),
        Identity::generate(),
        Some(video),
        None,
        None,
        None,
        |_| {},
        url,
        true,
    ));
    let (tcp, _) = listener.accept().await.unwrap();
    let _ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
    failure
        .set("The selected screen or window stopped sharing")
        .unwrap();
    drop(frames_tx);
    assert_eq!(
        timeout(Duration::from_secs(5), sender)
            .await
            .unwrap()
            .unwrap(),
        Err("The selected screen or window stopped sharing")
    );
}

#[tokio::test]
async fn a_replacement_capture_takes_over_without_ending_the_stream() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let share = |width: u32, fps: u32| {
        let (frames_tx, frames) = tokio::sync::mpsc::channel(3);
        let failure = Arc::new(OnceLock::new());
        let video = Video {
            settings: Settings {
                source: SourceId::Display(1),
                width,
                height: width * 9 / 16,
                fps,
                cursor: false,
                audio: false,
                follow: false,
            },
            frames,
            ready: Arc::new(AtomicBool::new(false)),
            keyframe: Arc::new(AtomicBool::new(true)),
            bitrate: Arc::new(AtomicU32::new(4_000_000)),
            av1: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            audio: None,
            audio_epoch: Arc::new(AtomicU64::new(0)),
            failure: failure.clone(),
            stats: Arc::default(),
        };
        (video, frames_tx, failure)
    };
    let (first, first_tx, _) = share(1280, 60);
    let (second, second_tx, second_failure) = share(1920, 240);
    let (swap, swaps) = tokio::sync::mpsc::unbounded_channel();
    let sender = tokio::spawn(run_stream(
        credentials(1),
        Identity::generate(),
        Some(first),
        Some(swaps),
        None,
        None,
        |_| {},
        url,
        true,
    ));
    let (tcp, _) = listener.accept().await.unwrap();
    let _ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
    // As `StreamHandle::change` does: the replacement first, then the old capture stops.
    swap.send(second).unwrap();
    drop(first_tx);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!sender.is_finished(), "the old capture closing must not end the stream");
    // The replacement's own end does end it, with its own reason.
    second_failure
        .set("The selected screen or window stopped sharing")
        .unwrap();
    drop(second_tx);
    assert_eq!(
        timeout(Duration::from_secs(5), sender)
            .await
            .unwrap()
            .unwrap(),
        Err("The selected screen or window stopped sharing")
    );
}

/// H.265 payloads as WebRTC sends them (RFC 7798): small NALs together, big ones cut up.
fn h265_payloads(frame: &[u8], max: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut together = vec![48 << 1, 1];
    for nal in crate::video_codec::nals(frame) {
        if nal.len() < 200 {
            together.extend((nal.len() as u16).to_be_bytes());
            together.extend(nal);
            continue;
        }
        if together.len() > 2 {
            out.push(std::mem::replace(&mut together, vec![48 << 1, 1]));
        }
        if nal.len() <= max {
            out.push(nal.to_vec());
            continue;
        }
        let count = (nal.len() - 2).div_ceil(max);
        for (i, part) in nal[2..].chunks(max).enumerate() {
            let flags = u8::from(i == 0) << 7 | u8::from(i + 1 == count) << 6;
            out.push([&[nal[0] & 0x81 | 49 << 1, nal[1], flags | nal[0] >> 1 & 63], part].concat());
        }
    }
    if together.len() > 2 {
        out.push(together);
    }
    out
}

/// A stream that changes codec under the viewer: each picture encoded by the graphics card,
/// encrypted, cut into packets, put together, decrypted and decoded, as when watching.
#[cfg(target_os = "windows")]
#[test]
#[ignore = "needs an NVIDIA RTX 40 or later and Windows' AV1 and HEVC extensions"]
fn every_codec_is_watched_from_the_encoder_to_the_picture() {
    use crate::screen::{hardware::{Config, Output}, nvenc::{Encoder, MAKE_H265}};
    let (width, height) = (1280u32, 720u32);
    let available = watchable();
    eprintln!("watchable: {available:?}");
    assert_eq!(available, Codec::PREFERRED);
    let server = Delivery::new();
    let mut alice = Dave::new(1, Some(2), 3).unwrap();
    let mut bob = Dave::new(2, Some(1), 3).unwrap();
    alice.session.set_external_sender(&server.external).unwrap();
    bob.session.set_external_sender(&server.external).unwrap();
    let (commit, welcome) = server.add(&mut alice, &bob.key_package().unwrap());
    alice.group_changed(29, &[&[0, 5], commit.as_slice()].concat()).unwrap();
    bob.group_changed(30, &[&[0, 5], welcome.as_slice()].concat()).unwrap();
    alice.execute(5).unwrap();
    bob.execute(5).unwrap();

    let sink = crate::video_receive::Output::new(|| {});
    let (decoder, _lost) = spawn_decoder(sink.clone()).unwrap();
    let mut receivers = Receivers::default();
    receivers.announce(1, 77).unwrap();
    let mut sequence = 65_500u16;
    let mut timestamp = 0u32;
    let mut late = None;
    for codec in [Codec::H264, Codec::Av1, Codec::H265, Codec::H264] {
        MAKE_H265.set(codec == Codec::H265);
        let config = Config {
            width,
            height,
            fps: 60,
            bit_rate: 6_000_000,
            max_bytes: crate::screen::MAX_ENCODED_BYTES,
            keyframe_interval: 3600,
            buffer_bits: 1_500_000,
            tuned: true,
        };
        let mut encoder = Encoder::new(config, codec == Codec::Av1, None).unwrap();
        MAKE_H265.set(false);
        let before = decoder.counters.pictures.load(Ordering::Relaxed);
        for index in 0..20u32 {
            let luma = 40 + index as u8 * 8;
            encoder
                .submit((width * height * 3 / 2) as usize, index == 0, |nv12| {
                    let (y, uv) = nv12.split_at_mut((width * height) as usize);
                    for (at, value) in y.iter_mut().enumerate() {
                        // Detail at the left, the picture's own brightness at the right.
                        *value = if (at as u32 % width) < width / 2 { (at as u32 * 7 + index * 13) as u8 / 2 + 40 } else { luma };
                    }
                    uv.fill(128);
                    Ok(())
                })
                .unwrap();
            let Some(Output::Picture(data, keyframe)) = encoder.take(true).unwrap() else { panic!("no picture") };
            assert_eq!(codec.is_keyframe(&data), index == 0 && keyframe, "{codec:?} {index}");
            let (kind, clear) = match codec {
                Codec::H264 => (davey::Codec::H264, crate::video_sps::normalize(&data).unwrap().to_vec()),
                Codec::H265 => (davey::Codec::H265, data.to_vec()),
                Codec::Av1 => (davey::Codec::AV1, data.to_vec()),
            };
            let sealed = alice.session.encrypt(davey::MediaType::VIDEO, kind, &clear).unwrap().into_owned();
            timestamp += 1500;
            let payloads: Vec<Vec<u8>> = match codec {
                Codec::H264 => crate::video::packetize(&sealed, &mut 0, 0, 77).unwrap().into_iter().map(|p| p.payload).collect(),
                Codec::H265 => h265_payloads(&sealed, 1100),
                Codec::Av1 => crate::video_av1::packetize(&sealed, &mut 0, 0, 77, 1100).unwrap().into_iter().map(|p| p.payload).collect(),
            };
            let count = payloads.len();
            for (i, payload) in payloads.into_iter().enumerate() {
                let rtp = crate::crypto::Rtp {
                    ssrc: 77,
                    sequence,
                    timestamp,
                    marker: i + 1 == count,
                    payload_type: codec.payload_types().0,
                    transport_sequence: None,
                    rotation: None,
                    recovered: false,
                    payload,
                };
                sequence = sequence.wrapping_add(1);
                let rtp = stream_video_packet(&mut receivers, rtp).unwrap();
                if let Some(received) = receivers.push_timed(rtp.ssrc, rtp.sequence, rtp.timestamp, rtp.marker, &rtp.payload) {
                    let frame = decrypt_video(&mut receivers, &mut bob, &received, false).expect("decrypts");
                    assert_eq!((frame.codec, frame.keyframe), (codec, index == 0));
                    assert!(crate::video_receive::offer(&decoder, frame).unwrap());
                }
                // A packet of the codec before, come late, changes nothing.
                if let Some((sequence, payload_type)) = late.take() {
                    let rtp = crate::crypto::Rtp { ssrc: 77, sequence, timestamp: 1, marker: true, payload_type, transport_sequence: None, rotation: None, recovered: false, payload: vec![1, 2, 3] };
                    assert!(stream_video_packet(&mut receivers, rtp).is_none());
                }
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while decoder.counters.pictures.load(Ordering::Relaxed) < before + u64::from(index) + 1 {
                assert!(std::time::Instant::now() < deadline, "{codec:?} picture {index} wasn't decoded");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        late = Some((sequence.wrapping_sub(1), codec.payload_types().0));
        // The last picture is published just after it's counted.
        std::thread::sleep(Duration::from_millis(100));
        let picture = sink.latest().unwrap();
        assert_eq!((picture.width, picture.height), (width, height));
        let at = ((height / 2 * width + width * 3 / 4) * 4) as usize;
        let expected = (f32::from(40u8 + 19 * 8 - 16) * 255.0 / 219.0) as i32;
        let shown = i32::from(picture.bytes[at]);
        let stats = sink.stats.snapshot();
        eprintln!("{codec:?}: {} {} brightness {shown}, expected {expected}", stats.codec, stats.engine);
        assert!((shown - expected).abs() <= 4);
        assert_eq!(stats.codec, codec.name());
        assert_eq!(decoder.counters.errors.load(Ordering::Relaxed), 0);
    }
}
