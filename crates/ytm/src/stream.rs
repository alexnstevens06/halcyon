use std::fmt::Write as _;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use reqwest::header::{COOKIE, HeaderValue, RANGE, USER_AGENT};
use rusty_ytdl::{Video, VideoFormat, VideoOptions, VideoQuality, VideoSearchOptions};
use serde::Deserialize;
use tokio::process::Command;

use crate::Error;

/// How an audio URL was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamVia {
    /// Direct InnerTube `/player` request. `client` is the player that answered.
    InnerTube {
        /// Player client name, such as `ios_producer`.
        client: &'static str,
    },
    /// `rusty_ytdl` deciphered a player response.
    RustyYtdl,
    /// `yt-dlp` printed a direct URL.
    YtDlp,
}

impl StreamVia {
    /// Short label for logs and `--probe`.
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::InnerTube { client } => format!("innertube:{client}"),
            Self::RustyYtdl => "rusty_ytdl".to_owned(),
            Self::YtDlp => "yt-dlp".to_owned(),
        }
    }
}

/// Which resolver to ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolver {
    /// InnerTube player clients, then `rusty_ytdl`, then `yt-dlp`.
    Auto,
    /// Skip straight to `yt-dlp`.
    YtDlpOnly,
}

/// Optional cookie material for player and media requests.
///
/// The header is never printed by [`Debug`].
#[derive(Clone, Default, PartialEq, Eq)]
pub struct StreamAuth {
    pub(crate) cookie_header: Option<String>,
}

impl std::fmt::Debug for StreamAuth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StreamAuth")
            .field("has_cookie", &self.cookie_header.is_some())
            .finish()
    }
}

impl StreamAuth {
    /// No cookies.
    #[must_use]
    pub fn anonymous() -> Self {
        Self::default()
    }

    /// `Cookie` header, or the contents of a Netscape cookie file.
    #[must_use]
    pub fn from_cookie_material(raw: &str) -> Self {
        let header = cookie_header_value(raw);
        Self {
            cookie_header: (!header.is_empty()).then_some(header),
        }
    }

    /// Header value, when one was stored.
    #[must_use]
    pub fn cookie_header(&self) -> Option<&str> {
        self.cookie_header.as_deref()
    }
}

/// A direct audio URL and the tool that produced it.
#[derive(Clone, PartialEq, Eq)]
pub struct AudioSource {
    url: String,
    via: StreamVia,
    cookie_header: Option<String>,
    title: Option<String>,
    artist: Option<String>,
}

impl std::fmt::Debug for AudioSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AudioSource")
            .field("via", &self.via)
            .field("has_cookie", &self.cookie_header.is_some())
            .finish_non_exhaustive()
    }
}

impl AudioSource {
    /// HTTP URL of the audio stream. It expires; do not cache it for long.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Resolver that produced [`Self::url`].
    #[must_use]
    pub fn via(&self) -> StreamVia {
        self.via
    }

    /// Cookie header that should ride along with the media request.
    #[must_use]
    pub fn cookie_header(&self) -> Option<&str> {
        self.cookie_header.as_deref()
    }

    /// Title from the player response, when that response included one.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Artist or channel from the player response.
    #[must_use]
    pub fn artist(&self) -> Option<&str> {
        self.artist.as_deref()
    }
}

/// Resolve an audio-only stream for a YouTube video id.
///
/// AAC in an MP4 container is preferred because the playback stack decodes it
/// with Symphonia. Opus-in-WebM is accepted only when nothing else is offered.
/// A URL is returned only after googlevideo answers a small range request.
///
/// # Errors
///
/// Returns [`Error::Stream`] when no resolver produces a URL googlevideo will
/// serve. A missing `yt-dlp` binary is not fatal unless it was the only option.
pub async fn audio_url(video_id: &str) -> Result<AudioSource, Error> {
    audio_url_with(video_id, Resolver::Auto).await
}

/// Resolve audio, honoring [`Resolver`].
///
/// # Errors
///
/// See [`audio_url`].
pub async fn audio_url_with(video_id: &str, resolver: Resolver) -> Result<AudioSource, Error> {
    audio_url_authed(video_id, resolver, &StreamAuth::anonymous()).await
}

/// Resolve audio and attach `auth` to the player request and to `yt-dlp`.
///
/// # Errors
///
/// See [`audio_url`].
pub async fn audio_url_authed(
    video_id: &str,
    resolver: Resolver,
    auth: &StreamAuth,
) -> Result<AudioSource, Error> {
    let cookie = auth.cookie_header();
    let http = http_client().map_err(|detail| Error::Stream {
        video_id: video_id.to_owned(),
        detail,
    })?;
    let mut notes = Vec::new();
    let mut title = None;
    let mut artist = None;

    if resolver == Resolver::Auto {
        for player in PLAYER_CLIENTS {
            match innertube_audio(&http, video_id, player, cookie).await {
                Ok(hit) => {
                    title = title.or(hit.title);
                    artist = artist.or(hit.artist);
                    if let Some(url) = hit.url {
                        match confirm_audio(&http, &url, cookie).await {
                            Ok(()) => {
                                return Ok(sourced(
                                    url,
                                    StreamVia::InnerTube {
                                        client: player.name,
                                    },
                                    cookie,
                                    title,
                                    artist,
                                ));
                            }
                            Err(error) => notes.push(format!("{}: {error}", player.name)),
                        }
                    } else if let Some(reason) = hit.reason {
                        notes.push(format!("{}: {reason}", player.name));
                    }
                }
                Err(error) => notes.push(format!("{}: {error}", player.name)),
            }
        }
        match rusty_url(video_id, cookie).await {
            Ok(url) => match confirm_audio(&http, &url, cookie).await {
                Ok(()) => {
                    return Ok(sourced(url, StreamVia::RustyYtdl, cookie, title, artist));
                }
                Err(error) => notes.push(format!("rusty_ytdl: {error}")),
            },
            Err(error) => notes.push(error.to_string()),
        }
    }

    match ytdlp_url(video_id, cookie).await {
        Ok(url) => match confirm_audio(&http, &url, cookie).await {
            Ok(()) => Ok(sourced(url, StreamVia::YtDlp, cookie, title, artist)),
            Err(error) => Err(Error::Stream {
                video_id: video_id.to_owned(),
                detail: join_notes(&notes, &format!("yt-dlp url rejected: {error}")),
            }),
        },
        Err(Error::YtDlpMissing) if resolver == Resolver::Auto && !notes.is_empty() => {
            Err(Error::Stream {
                video_id: video_id.to_owned(),
                detail: notes.join("; "),
            })
        }
        Err(error) => Err(Error::Stream {
            video_id: video_id.to_owned(),
            detail: join_notes(&notes, &error.to_string()),
        }),
    }
}

fn join_notes(notes: &[String], last: &str) -> String {
    if notes.is_empty() {
        last.to_owned()
    } else {
        format!("{}; {last}", notes.join("; "))
    }
}

fn sourced(
    url: String,
    via: StreamVia,
    cookie: Option<&str>,
    title: Option<String>,
    artist: Option<String>,
) -> AudioSource {
    AudioSource {
        url,
        via,
        cookie_header: cookie.map(str::to_owned),
        title,
        artist,
    }
}

struct PlayerClient {
    name: &'static str,
    client_name: &'static str,
    version: &'static str,
    client_id: u16,
    user_agent: &'static str,
    fields: &'static [(&'static str, &'static str)],
}

/// Clients that return an unciphered `url` (no signature) for AAC audio.
/// `ios_producer` is first: it offers mp4a only and does not require a PO token.
const PLAYER_CLIENTS: &[PlayerClient] = &[
    PlayerClient {
        name: "ios_producer",
        client_name: "IOS_PRODUCER",
        version: "0.147.945",
        client_id: 92,
        user_agent: "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
        fields: &[
            ("deviceMake", "Apple"),
            ("deviceModel", "iPhone16,2"),
            ("osName", "iPhone"),
            ("osVersion", "18.3.2.22D82"),
        ],
    },
    PlayerClient {
        name: "visionos",
        client_name: "VISIONOS",
        version: "1.02",
        client_id: 101,
        user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
        fields: &[
            ("deviceMake", "Apple"),
            ("deviceModel", "RealityDevice17,1"),
            ("osName", "visionOS"),
            ("osVersion", "26.5.23O471"),
        ],
    },
];

const MEDIA_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

fn http_client() -> Result<reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(4))
        .build()
        .map_err(|error| error.to_string())?;
    Ok(CLIENT.get_or_init(|| client).clone())
}

struct PlayerHit {
    url: Option<String>,
    title: Option<String>,
    artist: Option<String>,
    reason: Option<String>,
}

async fn innertube_audio(
    http: &reqwest::Client,
    video_id: &str,
    player: &PlayerClient,
    cookie: Option<&str>,
) -> Result<PlayerHit, String> {
    let mut client = serde_json::Map::new();
    client.insert("clientName".into(), player.client_name.into());
    client.insert("clientVersion".into(), player.version.into());
    client.insert("userAgent".into(), player.user_agent.into());
    client.insert("hl".into(), "en".into());
    for (key, value) in player.fields {
        client.insert((*key).into(), (*value).into());
    }
    let body = serde_json::json!({
        "context": { "client": client },
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
        "playbackContext": {
            "contentPlaybackContext": { "html5Preference": "HTML5_PREF_WANTS" }
        }
    });
    let mut request = http
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header(USER_AGENT, player.user_agent)
        .header("X-YouTube-Client-Name", player.client_id.to_string())
        .header("X-YouTube-Client-Version", player.version)
        .header("Origin", "https://www.youtube.com")
        .json(&body);
    if let Some(cookie) = cookie.filter(|value| !value.is_empty())
        && let Ok(value) = HeaderValue::from_str(cookie)
    {
        request = request.header(COOKIE, value);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("player status {}", response.status()));
    }
    let parsed: PlayerResponse = response.json().await.map_err(|error| error.to_string())?;
    let title = parsed
        .details
        .as_ref()
        .and_then(|details| details.title.clone())
        .filter(|value| !value.is_empty());
    let artist = parsed
        .details
        .as_ref()
        .and_then(|details| details.author.clone())
        .filter(|value| !value.is_empty());
    let reason = parsed.playability.as_ref().and_then(|status| {
        let state = status.status.as_deref().unwrap_or("");
        if state == "OK" || state.is_empty() {
            None
        } else {
            Some(status.reason.clone().unwrap_or_else(|| state.to_owned()))
        }
    });
    let url = parsed
        .streaming
        .as_ref()
        .and_then(|streaming| choose_audio(&streaming.formats));
    Ok(PlayerHit {
        url,
        title,
        artist,
        reason,
    })
}

#[derive(Deserialize)]
struct PlayerResponse {
    #[serde(rename = "playabilityStatus")]
    playability: Option<Playability>,
    #[serde(rename = "streamingData")]
    streaming: Option<StreamingData>,
    #[serde(rename = "videoDetails")]
    details: Option<VideoDetails>,
}

#[derive(Deserialize)]
struct Playability {
    status: Option<String>,
    reason: Option<String>,
}

#[derive(Deserialize)]
struct StreamingData {
    #[serde(default, rename = "adaptiveFormats")]
    formats: Vec<RawFormat>,
}

#[derive(Deserialize)]
struct VideoDetails {
    title: Option<String>,
    author: Option<String>,
}

#[derive(Deserialize)]
struct RawFormat {
    url: Option<String>,
    #[serde(rename = "mimeType")]
    mime: Option<String>,
    bitrate: Option<u64>,
    #[serde(rename = "signatureCipher")]
    signature_cipher: Option<String>,
    cipher: Option<String>,
}

fn choose_audio(formats: &[RawFormat]) -> Option<String> {
    let mut best: Option<(&RawFormat, (u8, u64))> = None;
    for format in formats {
        let Some(url) = format.url.as_deref() else {
            continue;
        };
        if format.signature_cipher.is_some() || format.cipher.is_some() {
            continue;
        }
        if !url.starts_with("http") {
            continue;
        }
        let mime = format.mime.as_deref().unwrap_or("");
        let rank = audio_rank(mime, format.bitrate.unwrap_or(0));
        if rank.0 == 0 {
            continue;
        }
        let replace = match best {
            None => true,
            Some((_, current)) => rank > current,
        };
        if replace {
            best = Some((format, rank));
        }
    }
    best.and_then(|(format, _)| format.url.clone())
}

fn audio_rank(mime: &str, bitrate: u64) -> (u8, u64) {
    let mime = mime.to_ascii_lowercase();
    if !mime.starts_with("audio/") {
        return (0, 0);
    }
    if mime.contains("mp4a.40.2") {
        (3, bitrate)
    } else if mime.contains("mp4a") || mime.contains("aac") {
        (2, bitrate)
    } else {
        (1, bitrate)
    }
}

async fn confirm_audio(
    http: &reqwest::Client,
    url: &str,
    cookie: Option<&str>,
) -> Result<(), String> {
    let mut request = http
        .get(url)
        .header(RANGE, "bytes=0-2047")
        .header(USER_AGENT, MEDIA_AGENT);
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
    if status.is_success() {
        return Ok(());
    }
    Err(format!("googlevideo {status}"))
}

async fn rusty_url(video_id: &str, cookie: Option<&str>) -> Result<String, Error> {
    let mut options = VideoOptions {
        quality: VideoQuality::HighestAudio,
        filter: VideoSearchOptions::Audio,
        ..VideoOptions::default()
    };
    if let Some(cookie) = cookie.filter(|value| !value.is_empty()) {
        options.request_options.cookies = Some(cookie.to_owned());
    }
    let video = Video::new_with_options(video_id, options).map_err(|error| Error::Stream {
        video_id: video_id.to_owned(),
        detail: error.to_string(),
    })?;
    let info = video.get_info().await.map_err(|error| Error::Stream {
        video_id: video_id.to_owned(),
        detail: error.to_string(),
    })?;
    pick_audio(&info.formats)
        .map(|format| format.url)
        .ok_or_else(|| Error::Stream {
            video_id: video_id.to_owned(),
            detail: "player response had no audio URL".to_owned(),
        })
}

fn pick_audio(formats: &[VideoFormat]) -> Option<VideoFormat> {
    let mut best: Option<&VideoFormat> = None;
    for format in formats {
        if !is_direct_audio(format) {
            continue;
        }
        let replace = match best {
            None => true,
            Some(current) => ranks_above(format, current),
        };
        if replace {
            best = Some(format);
        }
    }
    best.cloned()
}

fn is_direct_audio(format: &VideoFormat) -> bool {
    format.has_audio
        && !format.has_video
        && !format.is_hls
        && !format.is_dash_mpd
        && format.url.starts_with("http")
}

fn is_aac(format: &VideoFormat) -> bool {
    let container = format.mime_type.container.to_ascii_lowercase();
    let codec = format
        .mime_type
        .audio_codec
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    container == "mp4" || container == "m4a" || codec.contains("mp4a") || codec.contains("aac")
}

fn ranks_above(candidate: &VideoFormat, current: &VideoFormat) -> bool {
    match (is_aac(candidate), is_aac(current)) {
        (true, false) => true,
        (false, true) => false,
        _ => candidate.bitrate > current.bitrate,
    }
}

async fn ytdlp_url(video_id: &str, cookie: Option<&str>) -> Result<String, Error> {
    let url = format!("https://www.youtube.com/watch?v={video_id}");
    let cookie_file = TempCookie(
        cookie
            .filter(|value| !value.is_empty())
            .map(|value| write_cookie_file(video_id, value))
            .transpose()?,
    );
    // The default web player often answers a bot check from datacenter
    // addresses. These clients still return the audio YouTube serves.
    let mut command = Command::new("yt-dlp");
    command.args([
        "--extractor-args",
        "youtube:player_client=ios_producer,visionos;player_skip=webpage,configs,js",
        "-f",
        "bestaudio[ext=m4a]/bestaudio[acodec^=mp4a]/bestaudio",
        "-g",
        "--no-playlist",
        "--no-warnings",
    ]);
    if let Some(path) = cookie_file.0.as_ref() {
        command.arg("--cookies").arg(path);
    }
    let output = command.arg(&url).output().await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Error::YtDlpMissing
        } else {
            Error::YtDlp(error.to_string())
        }
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::YtDlp(stderr.trim().to_owned()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find(|line| line.starts_with("http"))
        .map(ToOwned::to_owned)
        .ok_or_else(|| Error::YtDlp("yt-dlp printed no URL".to_owned()))
}

struct TempCookie(Option<std::path::PathBuf>);

impl Drop for TempCookie {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn write_cookie_file(video_id: &str, cookie: &str) -> Result<std::path::PathBuf, Error> {
    let path = std::env::temp_dir().join(format!(
        "halcyon-cookies-{}-{video_id}.txt",
        std::process::id()
    ));
    std::fs::write(&path, netscape_cookie_file(cookie))
        .map_err(|error| Error::YtDlp(error.to_string()))?;
    #[cfg(unix)]
    {
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

/// Turn a `Cookie` header or a Netscape file into a single header value.
#[must_use]
pub(crate) fn cookie_header_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.contains('\t') {
        return trimmed.to_owned();
    }
    let mut pairs = Vec::new();
    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 7 || fields[5].is_empty() {
            continue;
        }
        let pair = format!("{}={}", fields[5], fields[6]);
        if !pairs.contains(&pair) {
            pairs.push(pair);
        }
    }
    pairs.join("; ")
}

/// Netscape cookie file body for `yt-dlp --cookies`.
#[must_use]
pub(crate) fn netscape_cookie_file(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains('\t') {
        return format!("{trimmed}\n");
    }
    let mut file = String::from("# Netscape HTTP Cookie File\n");
    for part in trimmed.split(';') {
        let Some((name, value)) = part.trim().split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() {
            continue;
        }
        for domain in [".youtube.com", ".google.com", "music.youtube.com"] {
            let flag = if domain.starts_with('.') {
                "TRUE"
            } else {
                "FALSE"
            };
            let _ = writeln!(file, "{domain}\t{flag}\t/\tTRUE\t0\t{name}\t{value}");
        }
    }
    file
}

#[cfg(test)]
mod tests {
    use super::{RawFormat, audio_rank, choose_audio, cookie_header_value, netscape_cookie_file};

    #[test]
    fn header_round_trip_keeps_pairs() {
        let header = cookie_header_value("SID=abc; HSID=def");
        assert_eq!(header, "SID=abc; HSID=def");
        let file = netscape_cookie_file(&header);
        assert!(file.contains(".youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc\n"));
        assert_eq!(cookie_header_value(&file), "SID=abc; HSID=def");
    }

    #[test]
    fn prefers_aac_lc_over_he_aac_and_skips_ciphered_urls() {
        let formats = [
            RawFormat {
                url: Some("https://example.test/low".into()),
                mime: Some("audio/mp4; codecs=\"mp4a.40.5\"".into()),
                bitrate: Some(50_000),
                signature_cipher: None,
                cipher: None,
            },
            RawFormat {
                url: Some("https://example.test/cipher".into()),
                mime: Some("audio/mp4; codecs=\"mp4a.40.2\"".into()),
                bitrate: Some(140_000),
                signature_cipher: Some("s=1".into()),
                cipher: None,
            },
            RawFormat {
                url: Some("https://example.test/aac".into()),
                mime: Some("audio/mp4; codecs=\"mp4a.40.2\"".into()),
                bitrate: Some(129_000),
                signature_cipher: None,
                cipher: None,
            },
        ];
        assert_eq!(
            choose_audio(&formats).as_deref(),
            Some("https://example.test/aac")
        );
        assert!(audio_rank("audio/mp4; codecs=\"mp4a.40.2\"", 1) > audio_rank("audio/webm", 9));
    }
}
