//! Test only: what was logged while something ran. Every test that reads the log
//! goes through here.
//!
//! tracing remembers, for every log line, whether anyone wants it, and one
//! answer holds for all threads. While only one subscriber has been registered,
//! a line reached for the first time asks the subscriber of the reaching thread
//! (tracing-core, `callsite.rs`). A test thread without one would switch the line
//! off for the test that is reading it. So the test process gets a global default
//! that takes nothing and answers "sometimes": from the first capture on, no
//! line is remembered as off, and each is decided when it is logged, by the
//! logging thread's subscriber.

use std::io::Write;
use std::sync::{Arc, Mutex, Once};
use tracing::level_filters::LevelFilter;
use tracing::subscriber::{DefaultGuard, Interest, Subscriber};
use tracing::{span, Dispatch, Event, Metadata};

/// Takes nothing. Its field is the level it asks for, `None` for every level.
struct Idle(Option<LevelFilter>);

impl Subscriber for Idle {
    fn max_level_hint(&self) -> Option<LevelFilter> {
        self.0
    }
    fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
        Interest::sometimes()
    }
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        false
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, _: &Event<'_>) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

fn ready() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // The global default is registered before it is in place. This one, at
        // level off, keeps every line unreached until both are registered, so
        // that each first reach then asks all of them.
        let first = Dispatch::new(Idle(Some(LevelFilter::OFF)));
        tracing::subscriber::set_global_default(Idle(None)).expect("the tests have no other global subscriber");
        drop(first);
    });
}

#[derive(Clone, Default)]
struct Said(Arc<Mutex<Vec<u8>>>);

impl Write for Said {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) struct Capture {
    said: Said,
    _guard: DefaultGuard,
}

impl Capture {
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.said.0.lock().unwrap()).into_owned()
    }
}

/// Everything logged on this thread, at every level, while the result lives.
pub(crate) fn capture() -> Capture {
    ready();
    let said = Said::default();
    let to = said.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || to.clone())
        .finish();
    Capture { said, _guard: tracing::subscriber::set_default(subscriber) }
}

/// `work` with a subscriber of the caller's own on this thread.
pub(crate) fn with_default<T>(log: impl Subscriber + Send + Sync + 'static, work: impl FnOnce() -> T) -> T {
    ready();
    tracing::subscriber::with_default(log, work)
}

/// Run alone (`--exact`) this fails without the global default, every time.
#[test]
fn a_line_first_reached_by_a_thread_without_a_capture_is_still_read() {
    fn before() {
        tracing::warn!("first reached before the capture");
    }
    fn during() {
        tracing::warn!("first reached during the capture");
    }
    let elsewhere = |line: fn()| std::thread::spawn(line).join().unwrap();
    elsewhere(before);
    let log = capture();
    elsewhere(during);
    before();
    during();
    let said = log.text();
    assert!(said.contains("first reached before the capture"), "{said}");
    assert!(said.contains("first reached during the capture"), "{said}");
    assert_eq!(said.lines().count(), 2, "only this thread's lines: {said}");
}
