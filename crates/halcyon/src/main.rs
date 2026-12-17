//! Halcyon, a native YouTube Music client.

mod audio;
mod mpris;
mod view;
mod worker;

use std::process::ExitCode;
use std::time::{Duration, Instant};

use ytm::{Music, Resolver};

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--search") => {
            headless_search(&args.next().unwrap_or_else(|| "miles davis".to_owned()))
        }
        Some("--play") => headless_play(
            &args
                .next()
                .unwrap_or_else(|| "miles davis so what".to_owned()),
        ),
        Some("--probe") => headless_probe(&args.next().unwrap_or_else(|| "dQw4w9WgXcQ".to_owned())),
        Some("--version" | "-V") => {
            println!("halcyon {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help" | "-h") => {
            println!(
                "halcyon {version}\n\n  halcyon                  open the window\n  halcyon --search QUERY    print search hits\n  halcyon --play ID|QUERY   play on the default audio device\n  halcyon --probe ID|QUERY  resolve and decode a few seconds, no window or audio device\n  halcyon --version         print the version\n\nA saved cookie, or HALCYON_COOKIE (header or Netscape file path), is sent on player and stream requests.",
                version = env!("CARGO_PKG_VERSION")
            );
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("unknown argument {other}");
            ExitCode::from(2)
        }
        None => {
            view::run();
            ExitCode::SUCCESS
        }
    }
}

fn headless_search(query: &str) -> ExitCode {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(search(query)) {
        Ok(page) => {
            for track in page.songs() {
                println!(
                    "song\t{}\t{}\t{}",
                    track.video_id(),
                    track.title(),
                    track.artist()
                );
            }
            for album in page.albums() {
                println!(
                    "album\t{}\t{}\t{}",
                    album.id(),
                    album.title(),
                    album.artist()
                );
            }
            for artist in page.artists() {
                println!("artist\t{}\t{}", artist.id(), artist.name());
            }
            if page.is_empty() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn headless_play(query: &str) -> ExitCode {
    if looks_like_video_id(query) {
        return play_id(query, query);
    }
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let tracks =
        match runtime.block_on(async { search(query).await.map(|page| page.songs().to_vec()) }) {
            Ok(tracks) if !tracks.is_empty() => tracks,
            Ok(_) => {
                eprintln!("no songs");
                return ExitCode::FAILURE;
            }
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        };
    let auth = runtime.block_on(load_auth());
    let mut resolved = None;
    for track in tracks.iter().take(6) {
        match runtime.block_on(ytm::audio_url_authed(
            track.video_id(),
            Resolver::Auto,
            &auth,
        )) {
            Ok(source) => {
                resolved = Some((track, source));
                break;
            }
            Err(error) => eprintln!("{error}"),
        }
    }
    let Some((track, source)) = resolved else {
        return ExitCode::FAILURE;
    };
    println!(
        "resolved\t{}\t{:?}\t{}",
        track.title(),
        source.via(),
        track.video_id()
    );
    play_source(
        track.title(),
        source.url(),
        track.duration(),
        source.cookie_header().map(str::to_owned),
    )
}

fn play_id(title: &str, video_id: &str) -> ExitCode {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let source = match runtime.block_on(async {
        let auth = load_auth().await;
        ytm::audio_url_authed(video_id, Resolver::Auto, &auth).await
    }) {
        Ok(source) => source,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    println!("resolved\t{title}\t{:?}\t{video_id}", source.via());
    play_source(
        title,
        source.url(),
        None,
        source.cookie_header().map(str::to_owned),
    )
}

fn headless_probe(query: &str) -> ExitCode {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(probe(query)) {
        Ok((title, artist, id, via, resolve_ms, stats)) => {
            println!(
                "probe\t{id}\t{title}\t{artist}\t{}\tresolve_ms={resolve_ms}\tfirst_audio_ms={}\tpeak={:.4}\tsamples={}",
                via.label(),
                stats.first_audio_ms,
                stats.peak,
                stats.samples
            );
            if stats.samples < 1_000 || stats.peak <= 0.0 {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn probe(
    query: &str,
) -> Result<
    (
        String,
        String,
        String,
        ytm::StreamVia,
        u128,
        crate::audio::ProbeStats,
    ),
    String,
> {
    let auth = load_auth().await;
    let searched = if looks_like_video_id(query) {
        None
    } else {
        let page = search(query).await.map_err(|error| error.to_string())?;
        let track = page.songs().first().ok_or_else(|| "no songs".to_owned())?;
        Some((
            track.title().to_owned(),
            track.artist().to_owned(),
            track.video_id().to_owned(),
        ))
    };
    let id = searched
        .as_ref()
        .map_or_else(|| query.to_owned(), |(_, _, id)| id.clone());
    let started = std::time::Instant::now();
    let source = ytm::audio_url_authed(&id, Resolver::Auto, &auth)
        .await
        .map_err(|error| error.to_string())?;
    let resolve_ms = started.elapsed().as_millis();
    let audio_started = Instant::now();
    let via = source.via();
    let title = searched
        .as_ref()
        .map(|(title, _, _)| title.clone())
        .or_else(|| source.title().map(str::to_owned))
        .unwrap_or_else(|| id.clone());
    let artist = searched
        .as_ref()
        .map(|(_, artist, _)| artist.clone())
        .or_else(|| source.artist().map(str::to_owned))
        .unwrap_or_default();
    let reader = crate::audio::open_stream(source.url(), source.cookie_header()).await?;
    let stats = tokio::task::spawn_blocking(move || {
        crate::audio::measure_decoded(reader, 3, audio_started)
    })
    .await
    .map_err(|error| error.to_string())??;
    Ok((title, artist, id, via, resolve_ms, stats))
}

fn play_source(
    title: &str,
    url: &str,
    duration: Option<Duration>,
    cookie: Option<String>,
) -> ExitCode {
    let engine = crate::audio::AudioEngine::spawn();
    engine.load(url.to_owned(), duration, cookie);
    let deadline = Instant::now() + Duration::from_secs(35);
    loop {
        let peak = engine.peak();
        let samples = engine.samples_written();
        if peak > 0.001 && samples > 8_000 {
            println!("playing\t{title}\tpeak={peak:.4}\tsamples={samples}");
            std::thread::sleep(Duration::from_secs(2));
            return ExitCode::SUCCESS;
        }
        if engine.playback() == crate::audio::Playback::Failed {
            eprintln!("{}", engine.error());
            return ExitCode::FAILURE;
        }
        if Instant::now() > deadline {
            eprintln!(
                "timed out waiting for audio (phase={:?} samples={samples} peak={peak})",
                engine.playback()
            );
            return ExitCode::FAILURE;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn looks_like_video_id(query: &str) -> bool {
    query.len() == 11
        && query
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

async fn load_auth() -> ytm::StreamAuth {
    if let Ok(raw) = std::env::var("HALCYON_COOKIE") {
        let material = read_cookie_material(&raw);
        if !material.trim().is_empty() {
            return ytm::StreamAuth::from_cookie_material(&material);
        }
    }
    let path = view::session_file();
    if !path.exists() {
        return ytm::StreamAuth::anonymous();
    }
    match Music::load(&path).await {
        Ok(music) => music.stream_auth(),
        Err(error) => {
            eprintln!("session: {error}");
            ytm::StreamAuth::anonymous()
        }
    }
}

fn read_cookie_material(raw: &str) -> String {
    let path = if let Some(rest) = raw.strip_prefix('~') {
        std::env::var_os("HOME")
            .map(|home| std::path::PathBuf::from(home).join(rest.trim_start_matches('/')))
    } else if raw.starts_with('/') {
        Some(std::path::PathBuf::from(raw))
    } else {
        None
    };
    path.filter(|path| path.is_file())
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_else(|| raw.to_owned())
}

async fn search(query: &str) -> Result<ytm::SearchPage, ytm::Error> {
    let music = Music::anonymous().await?;
    music.search(query).await
}
