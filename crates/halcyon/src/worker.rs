//! Tokio thread that owns the YouTube Music session.
//!
//! GPUI runs its own executor. `ytmapi-rs` and `reqwest` need a Tokio reactor,
//! so every network call happens here and the UI only sees messages.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use ytm::{
    Account, AlbumDetail, ArtistDetail, AudioSource, Library, Music, OauthPrompt, PlaylistDetail,
    Resolver, SearchPage,
};

/// Work the interface asks for.
#[derive(Debug)]
pub(crate) enum Job {
    /// Run a search.
    Search(String),
    /// Open an album.
    Album(String),
    /// Open an artist.
    Artist(String),
    /// Open a playlist the UI already has a title for.
    Playlist {
        id: String,
        title: String,
        thumbnail: Option<String>,
    },
    /// Load library and liked songs.
    Library,
    /// Store a browser cookie and use it.
    SignInCookie(String),
    /// Forget the saved session.
    SignOut,
    /// Start the OAuth device flow.
    BeginOauth,
    /// Exchange the device code after the listener approves it.
    FinishOauth,
    /// Resolve a playable audio URL.
    Resolve {
        video_id: String,
        resolver: Resolver,
    },
    /// Download cover art into the cache.
    CacheArt { key: String, url: String },
}

/// Results coming back to the interface.
#[derive(Debug)]
pub(crate) enum Event {
    /// Search finished.
    Search(Result<SearchPage, String>),
    /// Album finished.
    Album(Result<AlbumDetail, String>),
    /// Artist finished.
    Artist(Result<ArtistDetail, String>),
    /// Playlist finished.
    Playlist(Result<PlaylistDetail, String>),
    /// Library finished.
    Library(Result<Library, String>),
    /// The signed-in account changed.
    Account(Account),
    /// OAuth device prompt, or why it could not start.
    Oauth(Result<OauthPrompt, String>),
    /// OAuth finished.
    OauthDone(Result<Account, String>),
    /// Audio URL for a video id.
    Stream {
        video_id: String,
        result: Result<AudioSource, String>,
    },
    /// Cover art is on disk.
    Art { key: String, path: PathBuf },
    /// A message that is not tied to one screen.
    Notice(String),
}

/// Channel handle kept by the interface.
pub(crate) struct Backend {
    jobs: tokio::sync::mpsc::UnboundedSender<Job>,
    events: Receiver<Event>,
}

impl Backend {
    /// Spawn the client thread and load a saved session when one exists.
    #[must_use]
    pub(crate) fn spawn(session: PathBuf, art_dir: PathBuf) -> Self {
        let (jobs, incoming) = tokio::sync::mpsc::unbounded_channel();
        let (events_tx, events) = mpsc::channel();
        std::thread::Builder::new()
            .name("halcyon-ytm".to_owned())
            .spawn(move || run(incoming, events_tx, session, art_dir))
            .expect("the youtube music thread name is valid");
        Self { jobs, events }
    }

    /// Queue a job. Ignored if the thread has exited.
    pub(crate) fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    /// Drain finished work.
    pub(crate) fn poll(&self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            events.push(event);
        }
        events
    }
}

fn run(
    mut incoming: tokio::sync::mpsc::UnboundedReceiver<Job>,
    events: Sender<Event>,
    session: PathBuf,
    art_dir: PathBuf,
) {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = events.send(Event::Notice(error.to_string()));
            return;
        }
    };
    runtime.block_on(async move {
        let mut music = match Music::anonymous().await {
            Ok(music) => music,
            Err(error) => {
                let _ = events.send(Event::Notice(error.to_string()));
                return;
            }
        };
        if session.exists() {
            match Music::load(&session).await {
                Ok(loaded) => {
                    music = loaded;
                    let _ = events.send(Event::Account(music.account()));
                }
                Err(error) => {
                    let _ = events.send(Event::Notice(error.to_string()));
                }
            }
        }
        let http = reqwest::Client::builder()
            .user_agent("Halcyon/0.1")
            .build()
            .ok();
        while let Some(job) = incoming.recv().await {
            dispatch(&mut music, &events, &session, &art_dir, http.as_ref(), job).await;
        }
    });
}

async fn dispatch(
    music: &mut Music,
    events: &Sender<Event>,
    session: &Path,
    art_dir: &Path,
    http: Option<&reqwest::Client>,
    job: Job,
) {
    match job {
        Job::Search(query) => {
            let _ = events.send(Event::Search(
                music
                    .search(&query)
                    .await
                    .map_err(|error| error.to_string()),
            ));
        }
        Job::Album(id) => {
            let _ = events.send(Event::Album(
                music.album(&id).await.map_err(|error| error.to_string()),
            ));
        }
        Job::Artist(id) => {
            let _ = events.send(Event::Artist(
                music.artist(&id).await.map_err(|error| error.to_string()),
            ));
        }
        Job::Playlist {
            id,
            title,
            thumbnail,
        } => {
            let result = music
                .playlist(&id, title, thumbnail)
                .await
                .map_err(|error| error.to_string());
            let _ = events.send(Event::Playlist(result));
        }
        Job::Library => {
            let _ = events.send(Event::Library(
                music.library().await.map_err(|error| error.to_string()),
            ));
        }
        Job::SignInCookie(cookie) => match music.sign_in_cookie(&cookie, session).await {
            Ok(account) => {
                let _ = events.send(Event::Account(account));
            }
            Err(error) => {
                let _ = events.send(Event::Notice(error.to_string()));
            }
        },
        Job::SignOut => match music.sign_out(session).await {
            Ok(account) => {
                let _ = events.send(Event::Account(account));
            }
            Err(error) => {
                let _ = events.send(Event::Notice(error.to_string()));
            }
        },
        Job::BeginOauth => {
            let _ = events.send(Event::Oauth(
                music.begin_oauth().await.map_err(|error| error.to_string()),
            ));
        }
        Job::FinishOauth => {
            let _ = events.send(Event::OauthDone(
                music
                    .finish_oauth(session)
                    .await
                    .map_err(|error| error.to_string()),
            ));
        }
        Job::Resolve { video_id, resolver } => {
            let auth = music.stream_auth();
            let events = events.clone();
            let started = std::time::Instant::now();
            tokio::spawn(async move {
                let result = ytm::audio_url_authed(&video_id, resolver, &auth)
                    .await
                    .map_err(|error| error.to_string());
                if let Ok(source) = result.as_ref() {
                    log::info!(
                        "resolve {video_id} via {} in {} ms",
                        source.via().label(),
                        started.elapsed().as_millis()
                    );
                }
                let _ = events.send(Event::Stream { video_id, result });
            });
        }
        Job::CacheArt { key, url } => {
            if let Some(http) = http {
                match cache_art(http, art_dir, &key, &url).await {
                    Ok(path) => {
                        let _ = events.send(Event::Art { key, path });
                    }
                    Err(error) => log::debug!("art {key}: {error}"),
                }
            }
        }
    }
}

async fn cache_art(
    http: &reqwest::Client,
    directory: &Path,
    key: &str,
    url: &str,
) -> Result<PathBuf, String> {
    let key = safe_key(key);
    if key.is_empty() {
        return Err("empty art key".to_owned());
    }
    std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let response = http
        .get(url)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("art status {}", response.status()));
    }
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    let path = directory.join(format!("{key}.{}", extension(&bytes)));
    std::fs::write(&path, &bytes).map_err(|error| error.to_string())?;
    Ok(path)
}

fn safe_key(key: &str) -> String {
    key.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .take(80)
        .collect()
}

fn extension(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        "jpg"
    } else if bytes.starts_with(b"\x89PNG") {
        "png"
    } else if bytes.len() >= 12 && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "jpg"
    }
}

#[cfg(test)]
mod tests {
    use super::{extension, safe_key};

    #[test]
    fn sniffs_image_bytes() {
        assert_eq!(extension(&[0xFF, 0xD8, 0xFF]), "jpg");
        assert_eq!(extension(b"\x89PNG\r\n\x1a\n"), "png");
        assert_eq!(safe_key("ab/cd ef"), "abcdef");
    }
}
