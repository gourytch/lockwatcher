use std::sync::mpsc;
use std::sync::Mutex;

use lockwatcher_common::ipc::ServiceEvent;

/// Fan-out point for [`ServiceEvent`]s: every `Subscribe` connection ([`crate::pipe_server`])
/// registers a channel here and gets every event published from then on, until its receiving end
/// is dropped (the subscriber connection closed) — at which point `publish` prunes it lazily on
/// the next call, rather than needing an explicit unsubscribe.
#[derive(Default)]
pub struct Broadcaster {
    subscribers: Mutex<Vec<mpsc::Sender<ServiceEvent>>>,
}

impl Broadcaster {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&self) -> mpsc::Receiver<ServiceEvent> {
        let (tx, rx) = mpsc::channel();
        self.subscribers.lock().unwrap().push(tx);
        rx
    }

    pub fn publish(&self, event: ServiceEvent) {
        let mut subs = self.subscribers.lock().unwrap();
        subs.retain(|tx| tx.send(event.clone()).is_ok());
    }
}
