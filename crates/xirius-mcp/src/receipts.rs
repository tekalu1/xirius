//! Receipts survive a caller's timeout; the operation keeps its identity.
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;
use xirius_core::{
    CmdError,
    protocol::{Receipt, ReceiptState, VERSION},
};

#[derive(Clone)]
pub struct Receipts(Arc<Inner>);
struct Inner {
    records: Mutex<Records>,
    changed: Condvar,
    events: broadcast::Sender<Value>,
    stopped: AtomicBool,
}
#[derive(Default)]
struct Records {
    by_id: BTreeMap<String, Record>,
    order: VecDeque<String>,
    bytes: usize,
}
struct Record {
    waiters: usize,
    fingerprint: String,
    receipt: Receipt,
    result: Option<Value>,
}

impl Default for Receipts {
    fn default() -> Self {
        let (events, _) = broadcast::channel(1024);
        Self(Arc::new(Inner {
            records: Mutex::default(),
            changed: Condvar::new(),
            events,
            stopped: AtomicBool::new(false),
        }))
    }
}

impl Receipts {
    pub fn shutdown(&self) {
        self.0.stopped.store(true, Ordering::Release);
        let _ = self.0.events.send(json!({"shutdown": true}));
    }
    pub fn stopped(&self) -> bool {
        self.0.stopped.load(Ordering::Acquire)
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.0.events.subscribe()
    }

    /// Sends what a run had to tell (`export.stale`, EXP-023) down the event stream.
    pub fn publish(&self, event: Value) {
        let _ = self.0.events.send(event);
    }

    pub fn accept(&self, id: &str, command: &str, fingerprint: String) -> Result<bool, CmdError> {
        let mut records = self.0.records.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(record) = records.by_id.get(id) {
            if record.fingerprint != fingerprint {
                return Err(CmdError::conflict(
                    "同じ操作キーで異なる操作は実行できません",
                ));
            }
            return Ok(false);
        }
        const LIMIT: usize = 64 * 1024 * 1024;
        let Some(room) = LIMIT.checked_sub(fingerprint.len()) else {
            return Err(CmdError::range(
                "操作の大きさが受領証の保存上限を超えています",
            ));
        };
        // Find enough space before removing anything. Acceptance order differs
        // from both the spelling of request keys and the order of completion.
        if records.order.len() >= 4096 || records.bytes > room {
            let mut left = records.bytes;
            let mut evict = Vec::new();
            for key in &records.order {
                let old = &records.by_id[key];
                if old.receipt.state == ReceiptState::Completed && old.waiters == 0 {
                    evict.push(key.clone());
                    left -= old.fingerprint.len();
                    if left <= room {
                        break;
                    }
                }
            }
            if evict.is_empty() || left > room {
                return Err(CmdError::range(
                    "未完了または応答待ちの受領証が保存上限に達しています",
                ));
            }
            for key in evict {
                records.by_id.remove(&key);
            }
            let Records { order, by_id, .. } = &mut *records;
            order.retain(|key| by_id.contains_key(key));
            records.bytes = left;
        }
        records.bytes += fingerprint.len();
        records.order.push_back(id.into());
        let receipt = Receipt {
            id: id.into(),
            command: command.into(),
            state: ReceiptState::Accepted,
            command_protocol: VERSION,
        };
        let _ = self.0.events.send(json!({"receipt": receipt}));
        records.by_id.insert(
            id.into(),
            Record {
                waiters: 0,
                fingerprint,
                receipt,
                result: None,
            },
        );
        Ok(true)
    }

    pub fn update(&self, id: &str, state: ReceiptState, result: Option<Value>) {
        let mut records = self.0.records.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(record) = records.by_id.get_mut(id) {
            record.receipt.state = state;
            record.result = result;
            let _ = self
                .0
                .events
                .send(json!({"receipt": record.receipt, "result": record.result}));
            self.0.changed.notify_all();
        }
    }

    pub fn get(&self, id: &str) -> Result<Value, CmdError> {
        self.wait(id, Duration::ZERO)
    }

    /// Waits until the operation has started (or come to a person's answer, or finished),
    /// so a caller is told what it waits on instead of a bare "accepted".
    pub fn wait_started(&self, id: &str, timeout: Duration) -> Result<Value, CmdError> {
        self.wait_for(id, timeout, true)
    }

    /// Waits until the operation is done, however long that is. A person's answer is a
    /// result too (the operation then waits on them in the background).
    pub fn wait_done(&self, id: &str) -> Result<Value, CmdError> {
        loop {
            let value = self.wait(id, Duration::from_secs(60))?;
            if value["pending"] != true && value["receipt"]["state"] != "unknown" {
                return Ok(value);
            }
        }
    }

    pub fn wait(&self, id: &str, timeout: Duration) -> Result<Value, CmdError> {
        self.wait_for(id, timeout, false)
    }

    fn wait_for(&self, id: &str, timeout: Duration, start: bool) -> Result<Value, CmdError> {
        let mut records = self.0.records.lock().unwrap_or_else(|e| e.into_inner());
        // Pin this incarnation across the unlock, including the interval between
        // completion and waking up. A reused key must never answer an earlier call.
        records
            .by_id
            .get_mut(id)
            .ok_or_else(|| CmdError::not_found("受領証が見つかりません"))?
            .waiters += 1;
        let (mut records, timed) = self
            .0
            .changed
            .wait_timeout_while(records, timeout, |r| {
                let record = &r.by_id[id];
                record.result.is_none()
                    && if start {
                        record.receipt.state == ReceiptState::Accepted
                    } else {
                        record.receipt.state != ReceiptState::Completed
                    }
            })
            .unwrap_or_else(|e| e.into_inner());
        let record = records.by_id.get_mut(id).unwrap();
        record.waiters -= 1;
        let mut receipt = record.receipt.clone();
        if !start
            && receipt.state != ReceiptState::Accepted
            && timed.timed_out()
            && timeout != Duration::ZERO
            && record.result.is_none()
        {
            receipt.state = ReceiptState::Unknown;
        }
        let mut value = record
            .result
            .clone()
            .unwrap_or_else(|| json!({"ok": true, "pending": true}));
        value["receipt"] = json!(receipt);
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_cannot_be_evicted_under_either_waiter() {
        let r = Receipts::default();
        r.accept("first", "edit", "x".into()).unwrap();
        let calls = [true, false].map(|start| {
            let r = r.clone();
            std::thread::spawn(move || {
                let timeout = Duration::from_secs(10);
                if start {
                    r.wait_started("first", timeout)
                } else {
                    r.wait("first", timeout)
                }
            })
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let mut records = r.0.records.lock().unwrap();
            let old = records.by_id.get_mut("first").unwrap();
            if old.waiters == 2 {
                // Finish but hold back notification so acceptance wins the race.
                old.receipt.state = ReceiptState::Completed;
                old.result = Some(json!({"ok":true}));
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            drop(records);
            std::thread::yield_now();
        }
        for i in 0..4095 {
            r.accept(&i.to_string(), "edit", "x".into()).unwrap();
        }
        assert!(r.accept("next", "edit", "x".into()).is_err());
        r.0.changed.notify_all();
        for c in calls {
            assert_eq!(c.join().unwrap().unwrap()["ok"], true);
        }
        assert!(r.accept("next", "edit", "x".into()).unwrap());
        assert!(r.get("first").is_err());
    }
}
