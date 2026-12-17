//! Timers and reminders. They live in the backend (not in a session), so they still
//! fire after the conversation that set them has closed.

use crate::messages::{AppEvent, TimerRow};
use chrono::{DateTime, Local};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::UnboundedSender;

/// Something the app tells the user by itself.
#[derive(Debug, Clone, PartialEq)]
pub enum Notice {
    /// A timer or reminder is due (always spoken).
    Timer(String),
    /// A house alert (spoken only when the user enabled it).
    Alert(String),
}

struct Timer {
    id: u64,
    label: String,
    at: DateTime<Local>,
}

#[derive(Clone)]
pub struct TimerHub {
    timers: Arc<Mutex<Vec<Timer>>>,
    next_id: Arc<Mutex<u64>>,
    notices: UnboundedSender<Notice>,
    emit: Arc<dyn Fn(AppEvent) + Send + Sync>,
}

/// Longest timer accepted (24 h).
pub const MAX_TIMER_SECS: u64 = 24 * 3600;

impl TimerHub {
    pub fn new(notices: UnboundedSender<Notice>, emit: Arc<dyn Fn(AppEvent) + Send + Sync>) -> Self {
        Self {
            timers: Arc::default(),
            next_id: Arc::default(),
            notices,
            emit,
        }
    }

    pub fn list(&self) -> Vec<TimerRow> {
        let mut v: Vec<TimerRow> = self.timers.lock().unwrap().iter().map(|t| (t.label.clone(), t.at)).collect();
        v.sort_by_key(|t| t.1);
        v
    }

    fn publish(&self) {
        (self.emit)(AppEvent::Timers(self.list()));
    }

    /// Start a timer; returns when it fires.
    pub fn set(&self, secs: u64, label: &str) -> DateTime<Local> {
        let secs = secs.clamp(1, MAX_TIMER_SECS);
        let at = Local::now() + chrono::Duration::seconds(secs as i64);
        let id = {
            let mut n = self.next_id.lock().unwrap();
            *n += 1;
            *n
        };
        let label = if label.trim().is_empty() { "ตัวจับเวลา".to_string() } else { label.trim().to_string() };
        self.timers.lock().unwrap().push(Timer { id, label, at });
        self.publish();
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
            // Still there (not cancelled)?
            let fired = {
                let mut t = me.timers.lock().unwrap();
                t.iter().position(|x| x.id == id).map(|i| t.remove(i))
            };
            if let Some(t) = fired {
                me.publish();
                let _ = me.notices.send(Notice::Timer(t.label));
            }
        });
        at
    }

    /// Cancel timers whose label contains `query` (empty = all). Returns the labels removed.
    pub fn cancel(&self, query: &str) -> Vec<String> {
        let q = query.trim().to_lowercase();
        let mut removed = Vec::new();
        self.timers.lock().unwrap().retain(|t| {
            let hit = q.is_empty() || t.label.to_lowercase().contains(&q);
            if hit {
                removed.push(t.label.clone());
            }
            !hit
        });
        self.publish();
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timers_fire_once_and_can_be_cancelled() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = TimerHub::new(tx, Arc::new(|_| {}));
        hub.set(2, "ไข่ต้ม");
        hub.set(3, "ซักผ้า");
        hub.set(1, "");
        assert_eq!(hub.list().len(), 3);
        assert_eq!(hub.list()[0].0, "ตัวจับเวลา");
        assert_eq!(hub.cancel("ซัก"), vec!["ซักผ้า"]);
        tokio::time::sleep(std::time::Duration::from_millis(3600)).await;
        assert_eq!(rx.recv().await, Some(Notice::Timer("ตัวจับเวลา".into())));
        assert_eq!(rx.recv().await, Some(Notice::Timer("ไข่ต้ม".into())));
        assert!(rx.try_recv().is_err(), "the cancelled timer must not fire");
        assert!(hub.list().is_empty());
    }
}
