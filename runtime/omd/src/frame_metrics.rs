use std::fs::File;
use std::io::Write;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::time::Instant;

static TRACE: LazyLock<Option<Mutex<File>>> = LazyLock::new(|| {
    let path = std::env::var_os("OMD_FRAME_TRACE")?;
    crate::platform::create_private(std::path::Path::new(&path))
        .ok()
        .map(Mutex::new)
});

pub struct Stage {
    stage: &'static str,
    start: Option<(Instant, u64)>,
}

pub fn stage(name: &'static str) -> Stage {
    Stage {
        stage: name,
        start: TRACE
            .as_ref()
            .map(|_| (Instant::now(), crate::platform::thread_cpu_nanos())),
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Some((start, before)) = self.start {
            record(
                self.stage,
                start.elapsed().as_nanos(),
                crate::platform::thread_cpu_nanos().saturating_sub(before),
            );
        }
    }
}

pub fn waited(name: &'static str, deadline: Instant) {
    if TRACE.is_some() {
        record(name, deadline.elapsed().as_nanos(), 0);
    }
}

fn record(name: &str, wall: u128, used: u64) {
    if let Some(trace) = TRACE.as_ref()
        && let Ok(mut file) = trace.lock()
    {
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos());
        let _ = writeln!(
            file,
            "{{\"stage\":\"{name}\",\"wall_ns\":{wall},\"cpu_ns\":{used},\"at_ns\":{at}}}"
        );
    }
}
