//! The port driven by a fake adapter, both directions, no OS session.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

const WAIT: Duration = Duration::from_secs(1);

/// What the fake adapter was asked to publish.
#[derive(Debug, PartialEq)]
enum Call {
    Track(TrackMeta, Option<Vec<u8>>),
    Playback(Playback),
}

/// A media session that records calls and sets a flag when dropped.
struct FakeSession {
    calls: mpsc::Sender<Call>,
    dropped: Arc<AtomicBool>,
    _sink: EventSink,
}

impl MediaSessionPort for FakeSession {
    fn set_track(&mut self, meta: &TrackMeta, cover: Option<Cover>) {
        let _ = self
            .calls
            .send(Call::Track(meta.clone(), cover.map(|c| c.bytes)));
    }
    fn set_playback(&mut self, pb: &Playback) {
        let _ = self.calls.send(Call::Playback(pb.clone()));
    }
}

impl Drop for FakeSession {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

struct Harness {
    tx: Sender<Update>,
    thread: JoinHandle<()>,
    calls: mpsc::Receiver<Call>,
    events: mpsc::Receiver<SessionEvent>,
    dropped: Arc<AtomicBool>,
}

/// Start the session with a fake adapter that fires `fire` into its sink when built.
/// Track 1 has real art `[9, 9]`; every other track has none.
fn harness(fire: Vec<SessionEvent>) -> Harness {
    let (calls_tx, calls) = mpsc::channel();
    let (events_tx, events) = mpsc::channel();
    let dropped = Arc::new(AtomicBool::new(false));
    let flag = dropped.clone();
    let factory = move |sink: EventSink| {
        for ev in fire {
            sink(ev);
        }
        Some(FakeSession {
            calls: calls_tx,
            dropped: flag,
            _sink: sink,
        })
    };
    let sink: EventSink = Box::new(move |ev| {
        let _ = events_tx.send(ev);
    });
    let art = |id| {
        (id == 1).then(|| Cover {
            mime: "image/jpeg".into(),
            bytes: vec![9, 9],
        })
    };
    let (tx, thread) = start(factory, sink, art).expect("session thread starts");
    Harness {
        tx,
        thread,
        calls,
        events,
        dropped,
    }
}

fn meta(id: u32) -> TrackMeta {
    TrackMeta {
        id,
        title: format!("Track {id}"),
        artist: "Miles Davis".into(),
        album: "Kind of Blue".into(),
        duration_secs: 200.0,
    }
}

/// Join `thread`, failing the test if it is still running after [`WAIT`].
fn join_within_wait(thread: JoinHandle<()>) {
    let deadline = std::time::Instant::now() + WAIT;
    while !thread.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "session thread did not end"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    thread.join().expect("session thread did not panic");
}

#[test]
fn updates_reach_the_adapter_as_track_then_playback_with_a_cover() {
    let h = harness(vec![]);
    let pb = Playback {
        playing: true,
        stopped: false,
        position_secs: 12.5,
    };
    h.tx.send(Update::Track(meta(1))).unwrap();
    h.tx.send(Update::Playback(pb.clone())).unwrap();
    h.tx.send(Update::Track(meta(2))).unwrap();
    let next = || h.calls.recv_timeout(WAIT).expect("a published call");
    assert_eq!(next(), Call::Track(meta(1), Some(vec![9, 9])), "real art");
    assert_eq!(next(), Call::Playback(pb));
    let generated = now_playing_cover(None, "Kind of Blue", "Miles Davis").map(|c| c.bytes);
    assert_eq!(
        next(),
        Call::Track(meta(2), generated),
        "no art: the generated cover"
    );
}

#[test]
fn adapter_events_reach_the_sink_in_order_and_map_to_commands() {
    let h = harness(vec![SessionEvent::Next, SessionEvent::SetPosition(30.0)]);
    let next = || h.events.recv_timeout(WAIT).expect("an event");
    let (first, second) = (next(), next());
    assert_eq!(
        [first, second],
        [SessionEvent::Next, SessionEvent::SetPosition(30.0)]
    );
    assert_eq!(
        map_event(first, 0.0, 200.0),
        Some(SessionAction::Command(Command::Next))
    );
    assert_eq!(
        map_event(second, 0.0, 200.0),
        Some(SessionAction::Command(Command::Seek { secs: 30.0 }))
    );
}

#[test]
fn dropping_the_sender_ends_the_thread_and_drops_the_adapter() {
    let h = harness(vec![]);
    h.tx.send(Update::Track(meta(1))).unwrap();
    h.calls.recv_timeout(WAIT).expect("adapter is up");
    drop(h.tx);
    join_within_wait(h.thread);
    assert!(h.dropped.load(Ordering::SeqCst), "adapter dropped on close");
}

#[test]
fn an_unavailable_session_still_returns_a_sender_and_publishes_nothing() {
    let (calls_tx, calls) = mpsc::channel::<Call>();
    let factory = move |_sink: EventSink| -> Option<FakeSession> {
        drop(calls_tx);
        None
    };
    let (tx, thread) = start(factory, Box::new(|_| {}), |_| None).expect("thread starts");
    join_within_wait(thread);
    // The thread is gone: sends error, and the feed ignores that (no panic).
    assert!(tx.send(Update::Track(meta(1))).is_err());
    assert!(calls.recv_timeout(Duration::from_millis(50)).is_err());
}
