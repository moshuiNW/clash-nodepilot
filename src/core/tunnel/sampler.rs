//! Count accepted HTTP body bytes, keeping per-stream windows so a later
//! truncated response can be removed from the score without refunding its traffic.
use super::{download_stream, stream_limits, DownloadResult, TunnelErrorKind};
use futures::stream::{FuturesUnordered, StreamExt};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const WINDOW_MS: u64 = 250;
const WINDOW: Duration = Duration::from_millis(WINDOW_MS);
type Counts = [u64; 6]; // stream_limits caps parallel connections at six.

pub(crate) struct SampledDownload {
    pub outcome: DownloadResult,
    pub bps: Option<f64>,
    pub warmup_bytes: u64,
    pub curve_bps: Vec<f64>,
}

pub(crate) struct LiveDownload {
    pub bytes: u64,
    pub warmup_bytes: u64,
    pub transfer_ms: f64,
    pub curve_bps: Vec<f64>,
}

pub(super) struct Meter {
    recording: Mutex<Recording>,
    deadline: std::sync::OnceLock<tokio::time::Instant>,
}

impl Meter {
    // One deadline per source, even if some streams complete their handshake later.
    pub(super) fn window(&self, length: Duration) -> tokio::time::Sleep {
        let deadline = self
            .deadline
            .get_or_init(|| tokio::time::Instant::now() + length);
        tokio::time::sleep_until(*deadline)
    }
    pub(super) fn record(&self, stream: usize, accepted: u64) {
        if accepted > 0 {
            self.recording
                .lock()
                .unwrap()
                .push(Instant::now(), stream, accepted);
        }
    }
}

struct Recording {
    warmup: Duration,
    warmup_limit: u64,
    start: Option<Instant>,
    bytes: u64,
    warmed: Counts,
    windows: Vec<Counts>,
}

impl Recording {
    fn new(warmup_ms: u64, limit: Option<u64>) -> Self {
        Self {
            warmup: Duration::from_millis(warmup_ms),
            warmup_limit: limit.map_or(u64::MAX, |v| v / 4),
            start: None,
            bytes: 0,
            warmed: Counts::default(),
            windows: Vec::new(),
        }
    }

    fn push(&mut self, now: Instant, stream: usize, n: u64) {
        self.bytes += n;
        let elapsed = now.duration_since(*self.start.get_or_insert(now));
        if elapsed < self.warmup {
            if self.bytes <= self.warmup_limit {
                self.warmed[stream] += n;
                return;
            }
            // Start on a frame boundary so fast transfers still have a sample.
            self.warmup = elapsed;
        }
        let window = ((elapsed - self.warmup).as_millis() / WINDOW_MS as u128) as usize;
        if self.windows.len() <= window {
            self.windows.resize(window + 1, Counts::default());
        }
        self.windows[window][stream] += n;
    }

    fn measured(&self, now: Instant) -> Duration {
        self.start.map_or(Duration::ZERO, |start| {
            now.saturating_duration_since(start)
                .saturating_sub(self.warmup)
        })
    }

    fn live(&self, now: Instant) -> LiveDownload {
        let elapsed = self.measured(now);
        let complete = (elapsed.as_millis() / WINDOW_MS as u128) as usize;
        LiveDownload {
            bytes: self.bytes,
            warmup_bytes: self.warmed.iter().sum(),
            transfer_ms: elapsed.as_secs_f64() * 1000.0,
            curve_bps: (0..complete)
                .map(|i| self.window_bytes(i, &[true; 6]) as f64 / WINDOW.as_secs_f64())
                .collect(),
        }
    }

    fn window_bytes(&self, index: usize, valid: &[bool; 6]) -> u64 {
        self.windows
            .get(index)
            .map_or(0, |bytes| sum_valid(bytes, valid))
    }

    fn curve(&self, valid: &[bool; 6], elapsed: Duration, average: f64) -> Vec<f64> {
        if elapsed < WINDOW {
            return vec![average];
        }
        // Merge tiny tail windows with their predecessor to avoid spuriously
        // high peaks from the last frame. Include silent windows during stalls.
        let full = (elapsed.as_millis() / WINDOW_MS as u128) as usize;
        let tail = elapsed.as_secs_f64() - full as f64 * WINDOW.as_secs_f64();
        let count = full + usize::from(tail >= WINDOW.as_secs_f64() / 2.0);
        let mut values = Vec::with_capacity(count);
        for i in 0..count {
            let mut bytes = self.window_bytes(i, valid);
            let mut seconds = WINDOW.as_secs_f64();
            if i + 1 == count {
                if count == full {
                    bytes += self.window_bytes(full, valid);
                    seconds += tail;
                } else {
                    seconds = tail;
                }
            }
            values.push(bytes as f64 / seconds);
        }
        values
    }

    fn finish(
        self,
        mut outcome: DownloadResult,
        valid: [bool; 6],
        ended: Instant,
    ) -> SampledDownload {
        let mut warmup_bytes = self.warmed.iter().sum();
        let mut curve_bps = Vec::new();
        let mut bps = None;
        let measured = self.measured(ended);
        outcome.transfer_ms = measured.as_secs_f64() * 1000.0;
        if outcome.ok {
            let short_file = measured.is_zero() && self.windows.is_empty();
            if short_file {
                // A short file fit entirely in the warmup. Use a conservative
                // whole-request sample instead of pretending we ran a warmup.
                warmup_bytes = 0;
                outcome.transfer_ms = outcome.total_ms;
            } else {
                outcome.sample_bytes -= sum_valid(&self.warmed, &valid);
            }
            if outcome.sample_bytes == 0 {
                outcome.ok = false;
                outcome.error = Some("预热后未收到有效数据".into());
                outcome.error_kind = TunnelErrorKind::Timeout;
            } else {
                // A sub-200 ms burst can be mostly buffered before the body
                // reader wakes up. Include setup for these very short samples.
                let ms = if outcome.transfer_ms <= 200.0 {
                    let excluded_ms = if warmup_bytes > 0 {
                        self.warmup.as_secs_f64() * 1000.0
                    } else {
                        0.0
                    };
                    (outcome.total_ms - excluded_ms).max(1.0)
                } else {
                    outcome.transfer_ms
                };
                let average = outcome.sample_bytes as f64 * 1000.0 / ms;
                bps = Some(average);
                curve_bps = self.curve(&valid, measured, average);
            }
        }
        SampledDownload {
            outcome,
            bps,
            warmup_bytes,
            curve_bps,
        }
    }
}

fn sum_valid(bytes: &Counts, valid: &[bool; 6]) -> u64 {
    bytes
        .iter()
        .zip(valid)
        .filter_map(|(&n, &ok)| ok.then_some(n))
        .sum()
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn sampled_download_multi(
    url: &str,
    port: u16,
    streams: usize,
    timeout_ms: u64,
    max_bytes: Option<u64>,
    max_ms: Option<u64>,
    verify_tls: bool,
    cancel: &CancellationToken,
    warmup_ms: u64,
    mut progress: impl FnMut(LiveDownload),
) -> SampledDownload {
    let started = Instant::now();
    let meter = Meter {
        recording: Mutex::new(Recording::new(warmup_ms, max_bytes)),
        deadline: Default::default(),
    };
    let mut tasks = FuturesUnordered::new();
    for (index, limit) in stream_limits(streams, max_bytes).into_iter().enumerate() {
        let meter = &meter;
        tasks.push(async move {
            let result = download_stream(
                url,
                port,
                timeout_ms,
                limit,
                max_ms,
                &[],
                verify_tls,
                cancel,
                Some((meter, index)),
            )
            .await;
            (index, result)
        });
    }

    let mut outcome = DownloadResult::empty();
    let mut valid = [false; 6];
    let mut ended = started;
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + WINDOW, WINDOW);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let (index, result) = tokio::select! {
            next = tasks.next() => match next {
                Some(v) => v,
                None => break,
            },
            _ = ticks.tick() => {
                let update = meter.recording.lock().unwrap().live(Instant::now());
                if update.bytes > 0 {
                    progress(update);
                }
                continue;
            }
        };
        outcome.aborted |= result.aborted;
        outcome.bytes += result.bytes;
        if result.ok && result.bytes > 0 {
            valid[index] = true;
            ended = Instant::now();
            outcome.ok = true;
            outcome.status = result.status;
            outcome.sample_bytes += result.bytes;
            if let Some(ttfb) = result.ttfb_ms {
                outcome.ttfb_ms = Some(outcome.ttfb_ms.map_or(ttfb, |v| v.min(ttfb)));
            }
        } else if !outcome.ok && outcome.error.is_none() {
            outcome.error = result.error;
            outcome.error_kind = result.error_kind;
            outcome.status = result.status;
        }
    }
    drop(tasks);
    outcome.ok &= !outcome.aborted;
    if outcome.ok {
        outcome.error = None;
        outcome.error_kind = TunnelErrorKind::None;
    } else {
        ended = Instant::now();
        outcome.sample_bytes = 0;
    }
    outcome.total_ms = ended.duration_since(started).as_secs_f64() * 1000.0;
    meter
        .recording
        .into_inner()
        .unwrap()
        .finish(outcome, valid, ended)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn success(bytes: u64, sample_bytes: u64, total_ms: f64) -> DownloadResult {
        DownloadResult {
            ok: true,
            bytes,
            sample_bytes,
            total_ms,
            ..DownloadResult::empty()
        }
    }

    #[tokio::test]
    async fn later_streams_join_the_existing_measurement_window() {
        let meter = Meter {
            recording: Mutex::new(Recording::new(0, None)),
            deadline: Default::default(),
        };
        let first = meter.window(Duration::from_millis(500));
        let later = meter.window(Duration::from_millis(900));
        assert_eq!(first.deadline(), later.deadline());
    }
    #[test]
    fn warmup_and_failed_streams_are_charged_but_not_scored() {
        let at = Instant::now();
        let mut recording = Recording::new(100, Some(1000));
        recording.push(at, 0, 100);
        recording.push(at + Duration::from_millis(70), 1, 20);
        recording.push(at + Duration::from_millis(110), 0, 50);
        recording.push(at + Duration::from_millis(200), 1, 50);
        let live = recording.live(at + Duration::from_millis(360));
        assert_eq!(live.bytes, 220);
        assert_eq!(live.warmup_bytes, 120);
        assert_eq!(live.curve_bps, vec![400.0]);
        // Simulate a stall in the second window and a truncated second stream.
        recording.push(at + Duration::from_millis(620), 0, 100);
        let result = recording.finish(
            success(320, 250, 900.0),
            [true, false, false, false, false, false],
            at + Duration::from_millis(850),
        );
        assert_eq!(result.outcome.bytes, 320);
        assert_eq!(result.outcome.sample_bytes, 150);
        assert_eq!(result.outcome.transfer_ms, 750.0);
        assert_eq!(result.warmup_bytes, 120);
        assert_eq!(result.curve_bps, vec![200.0, 0.0, 400.0]);
        assert_eq!(result.bps, Some(200.0));
    }

    #[test]
    fn fast_transfer_preserves_the_measured_portion_of_its_byte_limit() {
        let at = Instant::now();
        let mut recording = Recording::new(1000, Some(400));
        recording.push(at, 0, 100);
        recording.push(at + Duration::from_millis(40), 0, 250);
        recording.push(at + Duration::from_millis(300), 0, 50);
        let result = recording.finish(
            success(400, 400, 400.0),
            [true; 6],
            at + Duration::from_millis(340),
        );
        assert_eq!(result.outcome.sample_bytes, 300);
        assert_eq!(result.warmup_bytes, 100);
        assert_eq!(result.bps, Some(1000.0));
        // The last 50 ms are merged with the full window.
        assert_eq!(result.curve_bps, vec![1000.0]);
    }

    #[test]
    fn short_files_complete_without_an_extra_request_or_an_inflated_peak() {
        let at = Instant::now();
        let mut recording = Recording::new(500, None);
        recording.push(at, 0, 10);
        let result = recording.finish(
            success(10, 10, 400.0),
            [true; 6],
            at + Duration::from_millis(310),
        );
        assert_eq!(result.bps, Some(25.0));
        assert_eq!(result.curve_bps, vec![25.0]);
        assert_eq!(result.warmup_bytes, 0);
    }
}
