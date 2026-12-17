//! MPRIS service so GNOME, KDE, and media keys can drive playback.
//!
//! The bus name is `org.mpris.MediaPlayer2.halcyon.instance<pid>`. If the
//! session bus is missing, Halcyon keeps playing and this task exits.

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use mpris_server::{Metadata, PlaybackStatus, Player, Time, TrackId};

/// Commands the UI sends to the MPRIS service.
#[derive(Debug)]
pub(crate) enum Update {
    /// Replace the current track metadata.
    Track {
        title: String,
        artist: String,
        album: String,
        art_url: Option<String>,
        duration: Duration,
    },
    /// Playback status visible to the desktop.
    Status(PlaybackStatus),
    /// Position report. MPRIS clients poll this.
    Position(Duration),
    /// Volume in the range `0.0..=1.0`.
    Volume(f32),
    /// Whether next and previous should be advertised.
    Caps { next: bool, previous: bool },
}

/// Method calls arriving from the desktop.
#[derive(Debug)]
pub(crate) enum MediaEvent {
    /// Play.
    Play,
    /// Pause.
    Pause,
    /// Toggle.
    PlayPause,
    /// Next track.
    Next,
    /// Previous track.
    Previous,
    /// Relative seek. MPRIS `Seek` is an offset.
    SeekBy(Duration),
    /// Absolute position from `SetPosition`.
    SetPosition(Duration),
    /// Volume change from the desktop.
    Volume(f32),
}

/// Background MPRIS server.
#[derive(Debug)]
pub(crate) struct MediaBus {
    updates: Sender<Update>,
    events: Receiver<MediaEvent>,
    _thread: Option<JoinHandle<()>>,
}

impl MediaBus {
    /// Connect to the session bus. Events stay queued if the bus is absent.
    #[must_use]
    pub(crate) fn spawn() -> Self {
        let (updates, incoming) = mpsc::channel();
        let (events_tx, events) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("halcyon-mpris".to_owned())
            .spawn(move || serve(incoming, events_tx))
            .expect("the mpris thread name is valid");
        Self {
            updates,
            events,
            _thread: Some(thread),
        }
    }

    /// Publish a state change. Dropped if the service has exited.
    pub(crate) fn publish(&self, update: Update) {
        let _ = self.updates.send(update);
    }

    /// Drain desktop method calls.
    pub(crate) fn poll(&self) -> Vec<MediaEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            events.push(event);
        }
        events
    }
}

fn serve(incoming: Receiver<Update>, events: Sender<MediaEvent>) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            log::warn!("mpris runtime: {error}");
            return;
        }
    };
    let local = tokio::task::LocalSet::new();
    runtime.block_on(local.run_until(async move {
        let bus_name = format!("halcyon.instance{}", std::process::id());
        let player = match Player::builder(&bus_name)
            .identity("Halcyon")
            .desktop_entry("halcyon")
            .can_play(true)
            .can_pause(true)
            .can_seek(true)
            .can_go_next(true)
            .can_go_previous(true)
            .can_control(true)
            .build()
            .await
        {
            Ok(player) => player,
            Err(error) => {
                log::warn!("mpris unavailable: {error}");
                return;
            }
        };
        connect(&player, &events);
        tokio::task::spawn_local(player.run());
        loop {
            match incoming.try_recv() {
                Ok(update) => apply(&player, update).await,
                Err(mpsc::TryRecvError::Empty) => {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
    }));
}

fn connect(player: &Player, events: &Sender<MediaEvent>) {
    let play = events.clone();
    player.connect_play(move |_| {
        let _ = play.send(MediaEvent::Play);
    });
    let pause = events.clone();
    player.connect_pause(move |_| {
        let _ = pause.send(MediaEvent::Pause);
    });
    let toggle = events.clone();
    player.connect_play_pause(move |_| {
        let _ = toggle.send(MediaEvent::PlayPause);
    });
    let next = events.clone();
    player.connect_next(move |_| {
        let _ = next.send(MediaEvent::Next);
    });
    let previous = events.clone();
    player.connect_previous(move |_| {
        let _ = previous.send(MediaEvent::Previous);
    });
    let seek = events.clone();
    player.connect_seek(move |_, offset| {
        let _ = seek.send(MediaEvent::SeekBy(duration_from_time(offset)));
    });
    let set_position = events.clone();
    player.connect_set_position(move |_, _, position| {
        let _ = set_position.send(MediaEvent::SetPosition(duration_from_time(position)));
    });
    let volume = events.clone();
    player.connect_set_volume(move |_, volume_value| {
        let _ = volume.send(MediaEvent::Volume(f32_from_volume(volume_value)));
    });
}

async fn apply(player: &Player, update: Update) {
    match update {
        Update::Track {
            title,
            artist,
            album,
            art_url,
            duration,
        } => {
            let track_id = TrackId::try_from("/org/mpris/MediaPlayer2/halcyon/current")
                .unwrap_or_else(|_| {
                    TrackId::try_from("/org/mpris/MediaPlayer2/TrackList/1")
                        .expect("the fallback track id is a valid object path")
                });
            let mut metadata = Metadata::builder()
                .trackid(track_id)
                .title(title)
                .artist([artist])
                .album(album)
                .length(time_from_duration(duration));
            if let Some(art_url) = art_url {
                metadata = metadata.art_url(art_url);
            }
            if let Err(error) = player.set_metadata(metadata.build()).await {
                log::warn!("mpris metadata: {error}");
            }
        }
        Update::Status(status) => {
            if let Err(error) = player.set_playback_status(status).await {
                log::warn!("mpris status: {error}");
            }
        }
        Update::Position(position) => {
            player.set_position(time_from_duration(position));
        }
        Update::Volume(volume) => {
            if let Err(error) = player.set_volume(f64::from(volume)).await {
                log::warn!("mpris volume: {error}");
            }
        }
        Update::Caps { next, previous } => {
            if let Err(error) = player.set_can_go_next(next).await {
                log::warn!("mpris next: {error}");
            }
            if let Err(error) = player.set_can_go_previous(previous).await {
                log::warn!("mpris previous: {error}");
            }
        }
    }
}

fn time_from_duration(duration: Duration) -> Time {
    let micros = i64::try_from(duration.as_micros()).unwrap_or(i64::MAX);
    Time::from_micros(micros)
}

fn duration_from_time(time: Time) -> Duration {
    let micros = time.as_micros();
    if micros <= 0 {
        Duration::ZERO
    } else {
        Duration::from_micros(u64::try_from(micros).unwrap_or(0))
    }
}

fn f32_from_volume(volume: f64) -> f32 {
    let clamped = volume.clamp(0.0, 1.0);
    format!("{clamped:.4}").parse::<f32>().unwrap_or(1.0)
}
