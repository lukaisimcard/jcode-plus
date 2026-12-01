//! Opt-in latency tracing for jcode+ (`JCODE_PLUS_PERF=<log file>`).
//!
//! Spans are aggregated per name and flushed every two seconds as one line per span:
//! `name n=<count> avg=<us> p95=<us> max=<us>`. Costs one relaxed atomic load when disabled.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static STATE: AtomicU8 = AtomicU8::new(0); // 0 unknown, 1 off, 2 on

struct Sink {
    file: std::fs::File,
    spans: HashMap<&'static str, Vec<u32>>,
    last_flush: Instant,
}

fn sink() -> &'static Mutex<Option<Sink>> {
    static SINK: OnceLock<Mutex<Option<Sink>>> = OnceLock::new();
    SINK.get_or_init(|| {
        let file = std::env::var_os("JCODE_PLUS_PERF")
            .filter(|p| !p.is_empty())
            .and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
        Mutex::new(file.map(|file| Sink { file, spans: HashMap::new(), last_flush: Instant::now() }))
    })
}

/// Whether tracing is on.
#[inline]
pub fn enabled() -> bool {
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = sink().lock().map(|s| s.is_some()).unwrap_or(false);
            STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        },
    }
}

/// Record one sample of `name`.
pub fn record(name: &'static str, d: Duration) {
    if !enabled() {
        return;
    }
    let Ok(mut guard) = sink().lock() else { return };
    let Some(s) = guard.as_mut() else { return };
    s.spans.entry(name).or_default().push(d.as_micros().min(u32::MAX as u128) as u32);
    if s.last_flush.elapsed() >= Duration::from_secs(2) {
        s.last_flush = Instant::now();
        let mut names: Vec<_> = s.spans.keys().copied().collect();
        names.sort_unstable();
        let mut out = String::new();
        for n in names {
            let v = s.spans.get_mut(n).unwrap();
            if v.is_empty() {
                continue;
            }
            v.sort_unstable();
            let sum: u64 = v.iter().map(|x| *x as u64).sum();
            let p95 = v[(v.len() * 95 / 100).min(v.len() - 1)];
            out.push_str(&format!(
                "{n} n={} avg={} p95={p95} max={}\n",
                v.len(),
                sum / v.len() as u64,
                v[v.len() - 1]
            ));
            v.clear();
        }
        out.push_str("--\n");
        let _ = s.file.write_all(out.as_bytes());
    }
}

/// Times a scope: `let _t = perf::span("draw");`.
pub struct Span(Option<(&'static str, Instant)>);

#[inline]
pub fn span(name: &'static str) -> Span {
    Span(enabled().then(|| (name, Instant::now())))
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Some((name, start)) = self.0 {
            record(name, start.elapsed());
        }
    }
}
