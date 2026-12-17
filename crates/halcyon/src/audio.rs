//! Symphonia decode (via rodio) and a cpal device stream.
//!
//! Media is read in fixed-size HTTP ranges. The decoder can start once the
//! first chunk is in hand, including when it seeks to a `moov` atom, instead
//! of waiting for googlevideo to finish a throttled full-file response.

use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use reqwest::header::{CONTENT_RANGE, COOKIE, HeaderValue, RANGE};
use rodio::source::SeekError;
use rodio::{Decoder, DeviceSinkBuilder, Player, Sample, Source};

const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Halcyon/0.1";

/// Bytes fetched per googlevideo request. Large enough for an AAC `moov` plus
/// the first samples, small enough that one round trip stays well under a second.
const CHUNK: u64 = 64 * 1024;

/// What the output device is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Playback {
    /// Nothing is loaded.
    Idle,
    /// A stream is opening or the decoder is probing headers.
    Loading,
    /// Samples are reaching the device.
    Playing,
    /// The device is held.
    Paused,
    /// The decoder reached the end of the current source.
    Ended,
    /// The device or the stream failed. See [`AudioEngine::error`].
    Failed,
}

enum Command {
    Load {
        url: String,
        duration: Option<Duration>,
        cookie: Option<String>,
    },
    Pause,
    Resume,
    Seek(Duration),
    Volume(f32),
}

struct Stats {
    phase: AtomicU8,
    position_ms: AtomicU64,
    duration_ms: AtomicU64,
    samples: AtomicU64,
    peak_bits: AtomicU32,
    error: std::sync::Mutex<String>,
}

impl Stats {
    fn new() -> Self {
        Self {
            phase: AtomicU8::new(phase_tag(Playback::Idle)),
            position_ms: AtomicU64::new(0),
            duration_ms: AtomicU64::new(0),
            samples: AtomicU64::new(0),
            peak_bits: AtomicU32::new(0),
            error: std::sync::Mutex::new(String::new()),
        }
    }

    fn set_phase(&self, phase: Playback) {
        self.phase.store(phase_tag(phase), Ordering::Relaxed);
    }

    fn observe(&self, sample: Sample) {
        self.samples.fetch_add(1, Ordering::Relaxed);
        let magnitude = sample.abs();
        let mut current = self.peak_bits.load(Ordering::Relaxed);
        while magnitude > Sample::from_bits(current) {
            match self.peak_bits.compare_exchange_weak(
                current,
                magnitude.to_bits(),
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(next) => current = next,
            }
        }
    }
}

/// Handle to the audio thread.
pub(crate) struct AudioEngine {
    commands: Sender<Command>,
    stats: Arc<Stats>,
    _thread: Option<JoinHandle<()>>,
}

impl AudioEngine {
    /// Start the device thread. A missing audio device leaves the engine in
    /// [`Playback::Failed`] instead of aborting the process.
    #[must_use]
    pub(crate) fn spawn() -> Self {
        let (commands, incoming) = mpsc::channel();
        let stats = Arc::new(Stats::new());
        let thread_stats = Arc::clone(&stats);
        let thread = std::thread::Builder::new()
            .name("halcyon-audio".to_owned())
            .spawn(move || audio_thread(incoming, thread_stats))
            .expect("the audio thread name is valid");
        Self {
            commands,
            stats,
            _thread: Some(thread),
        }
    }

    /// Open `url` and play it. `duration` is used until the decoder reports one.
    /// `cookie` is a `Cookie` header sent with the media request.
    pub(crate) fn load(&self, url: String, duration: Option<Duration>, cookie: Option<String>) {
        let _ = self.commands.send(Command::Load {
            url,
            duration,
            cookie,
        });
    }

    /// Hold the device.
    pub(crate) fn pause(&self) {
        let _ = self.commands.send(Command::Pause);
    }

    /// Continue after [`Self::pause`].
    pub(crate) fn resume(&self) {
        let _ = self.commands.send(Command::Resume);
    }

    /// Seek within the current source.
    pub(crate) fn seek(&self, position: Duration) {
        let _ = self.commands.send(Command::Seek(position));
    }

    /// Linear amplitude. `1.0` is unity.
    pub(crate) fn set_volume(&self, volume: f32) {
        let _ = self.commands.send(Command::Volume(volume.clamp(0.0, 1.0)));
    }

    /// Latest phase published by the audio thread.
    #[must_use]
    pub(crate) fn playback(&self) -> Playback {
        playback_from_tag(self.stats.phase.load(Ordering::Relaxed))
    }

    /// Played position.
    #[must_use]
    pub(crate) fn position(&self) -> Duration {
        Duration::from_millis(self.stats.position_ms.load(Ordering::Relaxed))
    }

    /// Duration of the loaded source, or zero when it is unknown.
    #[must_use]
    pub(crate) fn duration(&self) -> Duration {
        Duration::from_millis(self.stats.duration_ms.load(Ordering::Relaxed))
    }

    /// Samples pulled from the decoder since the last load.
    #[must_use]
    pub(crate) fn samples_written(&self) -> u64 {
        self.stats.samples.load(Ordering::Relaxed)
    }

    /// Peak absolute sample since the last load, in the range `0.0..=1.0` and above if the file is hot.
    #[must_use]
    pub(crate) fn peak(&self) -> f32 {
        Sample::from_bits(self.stats.peak_bits.load(Ordering::Relaxed))
    }

    /// Last device or stream error. Empty when the device is healthy.
    #[must_use]
    pub(crate) fn error(&self) -> String {
        self.stats
            .error
            .lock()
            .map(|error| error.clone())
            .unwrap_or_default()
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the audio thread owns the channel and the shared counters"
)]
fn audio_thread(incoming: Receiver<Command>, stats: Arc<Stats>) {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            fail(&stats, error.to_string());
            return;
        }
    };
    let opened = DeviceSinkBuilder::open_default_sink();
    let sink = match opened {
        Ok(mut sink) => {
            sink.log_on_drop(false);
            sink
        }
        Err(error) => {
            fail(&stats, error.to_string());
            return;
        }
    };
    let player = Player::connect_new(sink.mixer());
    let mut volume = 1.0;
    let mut playing = false;
    loop {
        let command = incoming.recv_timeout(Duration::from_millis(80));
        match command {
            Ok(Command::Load {
                url,
                duration,
                cookie,
            }) => {
                stats.samples.store(0, Ordering::Relaxed);
                stats.peak_bits.store(0, Ordering::Relaxed);
                stats.position_ms.store(0, Ordering::Relaxed);
                clear_error(&stats);
                stats.set_phase(Playback::Loading);
                let millis = duration.map_or(0, millis_u64);
                stats.duration_ms.store(millis, Ordering::Relaxed);
                player.stop();
                match runtime.block_on(open_stream(&url, cookie.as_deref())) {
                    Ok(reader) => match Decoder::new(reader) {
                        Ok(decoder) => {
                            if let Some(decoded) = decoder.total_duration() {
                                stats
                                    .duration_ms
                                    .store(millis_u64(decoded), Ordering::Relaxed);
                            }
                            player.append(Meter {
                                inner: decoder,
                                stats: Arc::clone(&stats),
                            });
                            player.set_volume(volume);
                            player.play();
                            playing = true;
                            stats.set_phase(Playback::Playing);
                        }
                        Err(error) => fail(&stats, error.to_string()),
                    },
                    Err(error) => fail(&stats, error),
                }
            }
            Ok(Command::Pause) => {
                player.pause();
                if playing {
                    stats.set_phase(Playback::Paused);
                }
            }
            Ok(Command::Resume) => {
                player.play();
                if playing {
                    stats.set_phase(Playback::Playing);
                }
            }
            Ok(Command::Seek(position)) => {
                if let Err(error) = player.try_seek(position) {
                    log::warn!("seek failed: {error}");
                }
                stats
                    .position_ms
                    .store(millis_u64(position), Ordering::Relaxed);
            }
            Ok(Command::Volume(next)) => {
                volume = next;
                player.set_volume(volume);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if playing {
            stats
                .position_ms
                .store(millis_u64(player.get_pos()), Ordering::Relaxed);
            let ended = player.empty() && stats.samples.load(Ordering::Relaxed) > 4_000;
            if ended && stats.phase.load(Ordering::Relaxed) == phase_tag(Playback::Playing) {
                stats.set_phase(Playback::Ended);
                playing = false;
            }
        }
    }
}

pub(crate) async fn open_stream(url: &str, cookie: Option<&str>) -> Result<ChunkedStream, String> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|error| error.to_string())?;
    let cookie = cookie.filter(|value| !value.is_empty()).map(str::to_owned);
    let handle = tokio::runtime::Handle::current();
    let (length, data) = fetch_range(&client, url, cookie.as_deref(), 0, None).await?;
    let mut stream = ChunkedStream {
        handle,
        client,
        url: url.to_owned(),
        cookie,
        length,
        pos: 0,
        chunks: Vec::new(),
        prefetch: std::sync::Mutex::new(None),
    };
    stream.insert(0, data);
    stream.queue_prefetch(CHUNK);
    Ok(stream)
}

/// Pull `seconds` of decoded audio and report how loud it was.
///
/// `started` is the instant after the URL was resolved, so
/// [`ProbeStats::first_audio_ms`] includes the first range request.
/// This does not open an output device.
pub(crate) fn measure_decoded(
    reader: impl std::io::Read + std::io::Seek + Send + Sync + 'static,
    seconds: u32,
    started: Instant,
) -> Result<ProbeStats, String> {
    let mut decoder = Decoder::new(reader).map_err(|error| error.to_string())?;
    let rate = u64::from(decoder.sample_rate().get());
    let channels = u64::from(decoder.channels().get());
    let limit = rate
        .saturating_mul(channels)
        .saturating_mul(u64::from(seconds))
        .max(1);
    let mut samples = 0u64;
    let mut peak = 0.0f32;
    let mut first_audio_ms = None;
    while samples < limit {
        let Some(sample) = decoder.next() else {
            break;
        };
        if first_audio_ms.is_none() {
            first_audio_ms = Some(started.elapsed().as_millis());
        }
        samples += 1;
        let magnitude = sample.abs();
        if magnitude > peak {
            peak = magnitude;
        }
    }
    Ok(ProbeStats {
        samples,
        peak,
        first_audio_ms: first_audio_ms.unwrap_or_else(|| started.elapsed().as_millis()),
    })
}

pub(crate) struct ProbeStats {
    pub(crate) samples: u64,
    pub(crate) peak: f32,
    pub(crate) first_audio_ms: u128,
}

/// Sparse HTTP reader. Each miss loads one [`CHUNK`] and returns it without
/// waiting for the rest of the file.
pub(crate) struct ChunkedStream {
    handle: tokio::runtime::Handle,
    client: reqwest::Client,
    url: String,
    cookie: Option<String>,
    length: u64,
    pos: u64,
    chunks: Vec<(u64, Vec<u8>)>,
    prefetch: std::sync::Mutex<Option<Inflight>>,
}

struct Inflight {
    start: u64,
    rx: Receiver<Result<Vec<u8>, String>>,
}

impl ChunkedStream {
    fn insert(&mut self, start: u64, data: Vec<u8>) {
        if data.is_empty() || self.chunks.iter().any(|(at, _)| *at == start) {
            return;
        }
        self.chunks.push((start, data));
    }

    fn covering(&self, pos: u64) -> Option<(u64, &[u8])> {
        self.chunks.iter().find_map(|(start, data)| {
            let end = start.saturating_add(u64::try_from(data.len()).unwrap_or(0));
            (pos >= *start && pos < end).then_some((*start, data.as_slice()))
        })
    }

    fn absorb_prefetch(&mut self) {
        let ready = {
            let mut slot = self
                .prefetch
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(inflight) = slot.as_ref() else {
                return;
            };
            match inflight.rx.try_recv() {
                Ok(result) => {
                    let start = inflight.start;
                    *slot = None;
                    Some((start, result))
                }
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    *slot = None;
                    None
                }
            }
        };
        if let Some((start, Ok(data))) = ready {
            self.insert(start, data);
        }
    }

    fn ensure(&mut self, pos: u64) -> std::io::Result<()> {
        if self.covering(pos).is_some() {
            return Ok(());
        }
        self.absorb_prefetch();
        if self.covering(pos).is_some() {
            return Ok(());
        }
        let start = pos - pos % CHUNK;
        let waited = {
            let mut slot = self
                .prefetch
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.take_if(|inflight| inflight.start == start)
        };
        if let Some(inflight) = waited {
            let data = inflight
                .rx
                .recv()
                .map_err(|error| std::io::Error::other(error.to_string()))?
                .map_err(std::io::Error::other)?;
            self.insert(start, data);
            return Ok(());
        }
        let data = self.fetch(start)?;
        self.insert(start, data);
        Ok(())
    }

    fn fetch(&self, start: u64) -> std::io::Result<Vec<u8>> {
        let client = self.client.clone();
        let url = self.url.clone();
        let cookie = self.cookie.clone();
        let length = self.length;
        self.handle
            .block_on(async move {
                fetch_range(&client, &url, cookie.as_deref(), start, Some(length)).await
            })
            .map(|(_, data)| data)
            .map_err(std::io::Error::other)
    }

    fn queue_prefetch(&self, start: u64) {
        if start >= self.length || self.covering(start).is_some() {
            return;
        }
        let mut slot = self
            .prefetch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot
            .as_ref()
            .is_some_and(|inflight| inflight.start == start)
        {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let client = self.client.clone();
        let url = self.url.clone();
        let cookie = self.cookie.clone();
        let length = self.length;
        self.handle.spawn(async move {
            let result = fetch_range(&client, &url, cookie.as_deref(), start, Some(length))
                .await
                .map(|(_, data)| data);
            let _ = tx.send(result);
        });
        *slot = Some(Inflight { start, rx });
    }
}

impl Read for ChunkedStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || self.pos >= self.length {
            return Ok(0);
        }
        self.ensure(self.pos)?;
        let Some((start, data)) = self.covering(self.pos) else {
            return Err(std::io::Error::other("missing media chunk"));
        };
        let offset = usize::try_from(self.pos - start).unwrap_or(0);
        let amount = (data.len() - offset).min(buf.len());
        buf[..amount].copy_from_slice(&data[offset..offset + amount]);
        self.pos += u64::try_from(amount).unwrap_or(0);
        let next = self.pos - self.pos % CHUNK + CHUNK;
        self.queue_prefetch(next);
        Ok(amount)
    }
}

impl Seek for ChunkedStream {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        let next = match from {
            SeekFrom::Start(pos) => i128::from(pos),
            SeekFrom::Current(delta) => i128::from(self.pos) + i128::from(delta),
            SeekFrom::End(delta) => i128::from(self.length) + i128::from(delta),
        };
        if next < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.pos = u64::try_from(next).unwrap_or(u64::MAX);
        Ok(self.pos)
    }
}

async fn fetch_range(
    client: &reqwest::Client,
    url: &str,
    cookie: Option<&str>,
    start: u64,
    length: Option<u64>,
) -> Result<(u64, Vec<u8>), String> {
    if let Some(length) = length
        && start >= length
    {
        return Ok((length, Vec::new()));
    }
    let end = start.saturating_add(CHUNK).saturating_sub(1);
    let end = length.map_or(end, |length| end.min(length.saturating_sub(1)));
    let mut request = client
        .get(url)
        .header(RANGE, format!("bytes={start}-{end}"));
    if let Some(cookie) = cookie.filter(|value| !value.is_empty())
        && let Ok(value) = HeaderValue::from_str(cookie)
    {
        request = request.header(COOKIE, value);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    let status = response.status();
    if status.as_u16() == 403 {
        return Err("googlevideo 403".to_owned());
    }
    if status != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(format!("googlevideo {status}"));
    }
    let total = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(content_range_total)
        .ok_or_else(|| "googlevideo range had no length".to_owned())?;
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    Ok((total, bytes.to_vec()))
}

fn content_range_total(header: &str) -> Option<u64> {
    header.rsplit_once('/').and_then(|(_, total)| {
        if total == "*" {
            None
        } else {
            total.parse().ok()
        }
    })
}

fn fail(stats: &Stats, message: String) {
    if let Ok(mut error) = stats.error.lock() {
        *error = message;
    }
    stats.set_phase(Playback::Failed);
}

fn clear_error(stats: &Stats) {
    if let Ok(mut error) = stats.error.lock() {
        error.clear();
    }
}

fn millis_u64(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn phase_tag(phase: Playback) -> u8 {
    match phase {
        Playback::Idle => 0,
        Playback::Loading => 1,
        Playback::Playing => 2,
        Playback::Paused => 3,
        Playback::Ended => 4,
        Playback::Failed => 5,
    }
}

fn playback_from_tag(tag: u8) -> Playback {
    match tag {
        1 => Playback::Loading,
        2 => Playback::Playing,
        3 => Playback::Paused,
        4 => Playback::Ended,
        5 => Playback::Failed,
        _ => Playback::Idle,
    }
}

struct Meter<S> {
    inner: S,
    stats: Arc<Stats>,
}

impl<S> Iterator for Meter<S>
where
    S: Iterator<Item = Sample>,
{
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        let sample = self.inner.next()?;
        self.stats.observe(sample);
        Some(sample)
    }
}

impl<S> Source for Meter<S>
where
    S: Source,
{
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, position: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(position)
    }
}

#[cfg(test)]
mod tests {
    use super::content_range_total;

    #[test]
    fn reads_total_from_content_range() {
        assert_eq!(
            content_range_total("bytes 0-65535/3449447"),
            Some(3_449_447)
        );
        assert_eq!(content_range_total("bytes 0-1/*"), None);
    }
}
