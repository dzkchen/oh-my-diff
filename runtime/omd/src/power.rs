use codex_utils_sleep_inhibitor::SleepInhibitor;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;

pub const MAX_DURATION_MS: u64 = 86_400_000;
const MIN_DURATION_MS: u64 = 60_000;
const REASON_BYTES: usize = 128;
const LEASES_PER_OWNER: usize = 4;

fn sleep_after(duration: Duration, expire: impl FnOnce() + Send + 'static) -> mpsc::Sender<()> {
    let (cancel, cancelled) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if cancelled.recv_timeout(duration) == Err(mpsc::RecvTimeoutError::Timeout) {
            expire();
        }
    });
    cancel
}

struct Idle(#[expect(dead_code, reason = "dropping it ends the request")] SleepInhibitor);

// SAFETY: on Windows it holds a power request handle, which belongs to the process and not to the thread that made it.
#[cfg(windows)]
unsafe impl Send for Idle {}

struct Lease {
    owner: String,
    source: String,
    _idle: Idle,
    _expiry: mpsc::Sender<()>,
}

type Records = Arc<Mutex<BTreeMap<String, Lease>>>;

#[derive(Default)]
pub struct Leases {
    records: Records,
    next: AtomicU64,
}

impl Leases {
    pub fn hold(&self, owner: &str, source: &str, arguments: &Value) -> Result<Value, String> {
        arguments["reason"]
            .as_str()
            .filter(|reason| !reason.is_empty() && reason.len() <= REASON_BYTES)
            .ok_or("power_request_invalid")?;
        let duration = arguments["max_duration_ms"]
            .as_u64()
            .filter(|ms| (MIN_DURATION_MS..=MAX_DURATION_MS).contains(ms))
            .ok_or("power_request_invalid")?;
        let mut records = self.records.lock().map_err(|_| "power_state_poisoned")?;
        if let Some(current) = arguments["lease"].as_str()
            && records
                .get(current)
                .is_some_and(|lease| lease.owner == owner)
        {
            return Ok(json!({"lease": current, "lid_closed": false}));
        }
        if records
            .values()
            .filter(|lease| lease.owner == owner)
            .count()
            >= LEASES_PER_OWNER
        {
            return Err("power_lease_limit".into());
        }
        let mut idle = SleepInhibitor::new(true);
        idle.set_turn_running(true);
        let lease = format!("power-{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        let end = {
            let (records, lease) = (Arc::downgrade(&self.records), lease.clone());
            move || {
                if let Some(records) = records.upgrade()
                    && let Ok(mut records) = records.lock()
                {
                    records.remove(&lease);
                }
            }
        };
        records.insert(
            lease.clone(),
            Lease {
                owner: owner.to_owned(),
                source: source.to_owned(),
                _idle: Idle(idle),
                _expiry: sleep_after(Duration::from_millis(duration), end),
            },
        );
        Ok(json!({"lease": lease, "lid_closed": false}))
    }

    pub fn release(&self, owner: &str, arguments: &Value) -> Result<Value, String> {
        let lease = arguments["lease"].as_str().ok_or("power_request_invalid")?;
        let mut records = self.records.lock().map_err(|_| "power_state_poisoned")?;
        let released = records
            .get(lease)
            .is_some_and(|record| record.owner == owner);
        if released {
            records.remove(lease);
        }
        Ok(json!({"released": released}))
    }

    pub fn retain(&self, sources: &BTreeMap<String, String>) {
        if let Ok(mut records) = self.records.lock() {
            records.retain(|_, lease| sources.get(&lease.owner) == Some(&lease.source));
        }
    }

    pub fn release_owner(&self, owner: &str) {
        if let Ok(mut records) = self.records.lock() {
            records.retain(|_, lease| lease.owner != owner);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut records) = self.records.lock() {
            records.clear();
        }
    }
}

#[cfg(test)]
#[path = "power_tests.rs"]
mod tests;
