use std::path::Path;

use serde::{Deserialize, Serialize};
use ytmapi_rs::auth::LoggedIn;
use ytmapi_rs::auth::browser::BrowserToken;
use ytmapi_rs::auth::noauth::NoAuthToken;
use ytmapi_rs::auth::oauth::{OAuthDeviceCode, OAuthToken};
use ytmapi_rs::common::{AlbumID, ArtistChannelID, PlaylistID, Thumbnail, YoutubeID};
use ytmapi_rs::parse::{
    AlbumSong, ArtistSong, GetArtist, GetArtistAlbums, LibraryPlaylist, PlaylistItem, PlaylistSong,
    PlaylistUploadSong, PlaylistVideo, SearchResultAlbum, SearchResultArtist, SearchResultSong,
};
use ytmapi_rs::{Client, YtMusic};

use crate::error::Error;
use crate::model::{
    AlbumDetail, AlbumRef, ArtistDetail, ArtistRef, Library, PlaylistDetail, PlaylistRef,
    SearchPage, Track, parse_clock,
};

const SONG_LIMIT: usize = 12;
const ROW_LIMIT: usize = 8;
const LIKED_PLAYLIST: &str = "LM";

/// Who the current session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Account {
    /// Search and playback without a Google account.
    Anonymous,
    /// A `Cookie` header or Netscape cookie file from music.youtube.com.
    Cookie,
    /// OAuth device flow. Requires a client id and secret in the environment.
    Oauth,
}

/// URL and code for the OAuth device flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OauthPrompt {
    url: String,
    user_code: String,
}

impl OauthPrompt {
    /// Page the listener opens to approve the device.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Code shown on that page.
    #[must_use]
    pub fn user_code(&self) -> &str {
        &self.user_code
    }
}

#[derive(Serialize, Deserialize)]
enum StoredSession {
    Cookie { cookie: String },
    Oauth { token: OAuthToken },
}

struct PendingOauth {
    client: Client,
    code: OAuthDeviceCode,
    client_id: String,
    client_secret: String,
}

enum Inner {
    Anonymous(YtMusic<NoAuthToken>),
    Cookie(YtMusic<BrowserToken>),
    Oauth(YtMusic<OAuthToken>),
}

/// A YouTube Music session. Cheap to keep; it owns an HTTP connection pool.
pub struct Music {
    inner: Inner,
    pending_oauth: Option<PendingOauth>,
    /// Normalized `Cookie` header for player and stream requests. Absent for
    /// anonymous and OAuth sessions.
    cookie_header: Option<String>,
}

impl std::fmt::Debug for Music {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Music")
            .field("account", &self.account())
            .finish_non_exhaustive()
    }
}

impl Music {
    /// Anonymous session. Search and playback work; library calls do not.
    ///
    /// # Errors
    ///
    /// Returns an error when the HTTP client cannot be built or the innertube
    /// visitor handshake fails.
    pub async fn anonymous() -> Result<Self, Error> {
        Ok(Self {
            inner: Inner::Anonymous(YtMusic::new_unauthenticated().await?),
            pending_oauth: None,
            cookie_header: None,
        })
    }

    /// Session from a browser cookie string.
    ///
    /// # Errors
    ///
    /// Returns an error when the cookie is rejected.
    pub async fn from_cookie(cookie: &str) -> Result<Self, Error> {
        let header = crate::stream::cookie_header_value(cookie);
        Ok(Self {
            inner: Inner::Cookie(YtMusic::from_cookie(&header).await?),
            pending_oauth: None,
            cookie_header: Some(header),
        })
    }

    /// Read a session previously written by sign-in.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Session`] for a missing, truncated, or rejected file.
    pub async fn load(path: &Path) -> Result<Self, Error> {
        let bytes = std::fs::read(path).map_err(|error| Error::Session(error.to_string()))?;
        let stored: StoredSession =
            serde_json::from_slice(&bytes).map_err(|error| Error::Session(error.to_string()))?;
        match stored {
            StoredSession::Cookie { cookie } => Self::from_cookie(&cookie).await,
            StoredSession::Oauth { token } => Ok(Self {
                inner: Inner::Oauth(YtMusic::from_auth_token(token)),
                pending_oauth: None,
                cookie_header: None,
            }),
        }
    }

    /// Current account kind.
    #[must_use]
    pub fn account(&self) -> Account {
        match self.inner {
            Inner::Anonymous(_) => Account::Anonymous,
            Inner::Cookie(_) => Account::Cookie,
            Inner::Oauth(_) => Account::Oauth,
        }
    }

    /// Replace the session with a cookie and remember it.
    ///
    /// # Errors
    ///
    /// Returns an error when the cookie is rejected or the file cannot be written.
    pub async fn sign_in_cookie(&mut self, cookie: &str, path: &Path) -> Result<Account, Error> {
        let header = crate::stream::cookie_header_value(cookie);
        let music = YtMusic::from_cookie(&header).await?;
        self.inner = Inner::Cookie(music);
        self.pending_oauth = None;
        self.cookie_header = Some(header.clone());
        write_session(path, &StoredSession::Cookie { cookie: header })?;
        Ok(Account::Cookie)
    }

    /// Cookie header to send on player and media requests, when this session has one.
    #[must_use]
    pub fn stream_auth(&self) -> crate::stream::StreamAuth {
        crate::stream::StreamAuth {
            cookie_header: self.cookie_header.clone(),
        }
    }

    /// Drop credentials and delete the saved session.
    ///
    /// # Errors
    ///
    /// Returns an error when a new anonymous client cannot be created.
    pub async fn sign_out(&mut self, path: &Path) -> Result<Account, Error> {
        self.inner = Inner::Anonymous(YtMusic::new_unauthenticated().await?);
        self.pending_oauth = None;
        self.cookie_header = None;
        if path.exists() {
            std::fs::remove_file(path).map_err(|error| Error::Session(error.to_string()))?;
        }
        Ok(Account::Anonymous)
    }

    /// Start the OAuth device flow.
    ///
    /// Reads `HALCYON_OAUTH_CLIENT_ID` and `HALCYON_OAUTH_CLIENT_SECRET`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::OauthNotConfigured`] when either variable is missing,
    /// or an API error when Google rejects the client.
    pub async fn begin_oauth(&mut self) -> Result<OauthPrompt, Error> {
        let client_id = std::env::var("HALCYON_OAUTH_CLIENT_ID")
            .ok()
            .filter(|value| !value.is_empty())
            .ok_or(Error::OauthNotConfigured)?;
        let client_secret = std::env::var("HALCYON_OAUTH_CLIENT_SECRET")
            .ok()
            .filter(|value| !value.is_empty())
            .ok_or(Error::OauthNotConfigured)?;
        let client = Client::new()?;
        let (code, url) =
            ytmapi_rs::generate_oauth_code_and_url(&client, client_id.clone()).await?;
        let user_code = url
            .split("user_code=")
            .nth(1)
            .unwrap_or("")
            .split(['&', '#'])
            .next()
            .unwrap_or("")
            .to_owned();
        self.pending_oauth = Some(PendingOauth {
            client,
            code,
            client_id,
            client_secret,
        });
        Ok(OauthPrompt { url, user_code })
    }

    /// Finish the OAuth flow after the listener approves the device.
    ///
    /// # Errors
    ///
    /// Returns an error when [`Self::begin_oauth`] was not called, Google has
    /// not approved the device yet, or the session file cannot be written.
    pub async fn finish_oauth(&mut self, path: &Path) -> Result<Account, Error> {
        let pending = self
            .pending_oauth
            .take()
            .ok_or_else(|| Error::Message("start sign-in before continuing".to_owned()))?;
        let token = match ytmapi_rs::generate_oauth_token(
            &pending.client,
            pending.code,
            pending.client_id,
            pending.client_secret,
        )
        .await
        {
            Ok(token) => token,
            Err(error) => {
                return Err(error.into());
            }
        };
        self.inner = Inner::Oauth(YtMusic::from_auth_token(token.clone()));
        self.cookie_header = None;
        write_session(path, &StoredSession::Oauth { token })?;
        Ok(Account::Oauth)
    }

    /// Search songs, albums, and artists.
    ///
    /// # Errors
    ///
    /// Returns an error when YouTube Music rejects the query.
    pub async fn search(&self, query: &str) -> Result<SearchPage, Error> {
        let (songs, albums, artists) = tokio::try_join!(
            search_songs(&self.inner, query),
            search_albums(&self.inner, query),
            search_artists(&self.inner, query),
        )?;
        Ok(SearchPage::new(songs, albums, artists))
    }

    /// Album details and tracks.
    ///
    /// # Errors
    ///
    /// Returns an error when the album id is unknown.
    pub async fn album(&self, album_id: &str) -> Result<AlbumDetail, Error> {
        fetch_album(&self.inner, album_id).await
    }

    /// Artist top songs, albums, and singles.
    ///
    /// # Errors
    ///
    /// Returns an error when the channel id is unknown.
    pub async fn artist(&self, channel_id: &str) -> Result<ArtistDetail, Error> {
        fetch_artist(&self.inner, channel_id).await
    }

    /// Tracks in a playlist.
    ///
    /// # Errors
    ///
    /// Returns an error when the playlist cannot be read.
    pub async fn playlist(
        &self,
        playlist_id: &str,
        title: impl Into<String>,
        thumbnail: Option<String>,
    ) -> Result<PlaylistDetail, Error> {
        fetch_playlist(&self.inner, playlist_id, Some(title.into()), thumbnail).await
    }

    /// Saved playlists and liked songs.
    ///
    /// # Errors
    ///
    /// Returns [`Error::AuthRequired`] when the session is anonymous, or an
    /// API error when the library itself cannot be listed. A failure limited
    /// to liked songs is reported on [`Library::liked_error`] instead.
    pub async fn library(&self) -> Result<Library, Error> {
        match &self.inner {
            Inner::Anonymous(_) => Err(Error::AuthRequired {
                feature: "your library",
            }),
            Inner::Cookie(client) => library_of(client).await,
            Inner::Oauth(client) => library_of(client).await,
        }
    }
}

fn write_session(path: &Path, stored: &StoredSession) -> Result<(), Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| Error::Session(error.to_string()))?;
    }
    let bytes =
        serde_json::to_vec_pretty(stored).map_err(|error| Error::Session(error.to_string()))?;
    std::fs::write(path, bytes).map_err(|error| Error::Session(error.to_string()))?;
    Ok(())
}

async fn search_songs(inner: &Inner, query: &str) -> Result<Vec<Track>, Error> {
    let songs = match inner {
        Inner::Anonymous(client) => client.search_songs(query).await?,
        Inner::Cookie(client) => client.search_songs(query).await?,
        Inner::Oauth(client) => client.search_songs(query).await?,
    };
    Ok(songs
        .into_iter()
        .take(SONG_LIMIT)
        .map(track_from_song)
        .collect())
}

async fn search_albums(inner: &Inner, query: &str) -> Result<Vec<AlbumRef>, Error> {
    let albums = match inner {
        Inner::Anonymous(client) => client.search_albums(query).await?,
        Inner::Cookie(client) => client.search_albums(query).await?,
        Inner::Oauth(client) => client.search_albums(query).await?,
    };
    Ok(albums
        .into_iter()
        .take(ROW_LIMIT)
        .map(album_from_search)
        .collect())
}

async fn search_artists(inner: &Inner, query: &str) -> Result<Vec<ArtistRef>, Error> {
    let artists = match inner {
        Inner::Anonymous(client) => client.search_artists(query).await?,
        Inner::Cookie(client) => client.search_artists(query).await?,
        Inner::Oauth(client) => client.search_artists(query).await?,
    };
    Ok(artists
        .into_iter()
        .take(ROW_LIMIT)
        .map(artist_from_search)
        .collect())
}

async fn fetch_album(inner: &Inner, album_id: &str) -> Result<AlbumDetail, Error> {
    let album = match inner {
        Inner::Anonymous(client) => client.get_album(AlbumID::from_raw(album_id)).await?,
        Inner::Cookie(client) => client.get_album(AlbumID::from_raw(album_id)).await?,
        Inner::Oauth(client) => client.get_album(AlbumID::from_raw(album_id)).await?,
    };
    let artist = join_names(album.artists.iter().map(|person| person.name.as_str()));
    let thumb = best_thumb(&album.thumbnails);
    let year = if album.year.is_empty() {
        None
    } else {
        Some(album.year)
    };
    let summary = AlbumRef::new(
        album_id,
        album.title.clone(),
        artist.clone(),
        year,
        thumb.clone(),
    );
    let tracks = album
        .tracks
        .into_iter()
        .map(|song| track_from_album(song, &artist, &album.title, thumb.clone()))
        .collect();
    Ok(AlbumDetail::new(summary, tracks))
}

async fn fetch_artist(inner: &Inner, channel_id: &str) -> Result<ArtistDetail, Error> {
    let artist = match inner {
        Inner::Anonymous(client) => {
            client
                .get_artist(ArtistChannelID::from_raw(channel_id))
                .await?
        }
        Inner::Cookie(client) => {
            client
                .get_artist(ArtistChannelID::from_raw(channel_id))
                .await?
        }
        Inner::Oauth(client) => {
            client
                .get_artist(ArtistChannelID::from_raw(channel_id))
                .await?
        }
    };
    Ok(artist_detail(channel_id, artist))
}

fn artist_detail(channel_id: &str, artist: GetArtist) -> ArtistDetail {
    let thumb = best_thumb(&artist.thumbnails);
    let summary = ArtistRef::new(channel_id, artist.name.clone(), thumb.clone());
    let songs = artist
        .top_releases
        .songs
        .map(|section| {
            section
                .results
                .into_iter()
                .take(SONG_LIMIT)
                .map(|song| track_from_artist_song(song, thumb.clone()))
                .collect()
        })
        .unwrap_or_default();
    let mut albums = albums_from_section(artist.top_releases.albums, &artist.name);
    albums.extend(albums_from_section(
        artist.top_releases.singles,
        &artist.name,
    ));
    ArtistDetail::new(summary, songs, albums)
}

fn albums_from_section(section: Option<GetArtistAlbums>, artist: &str) -> Vec<AlbumRef> {
    section
        .map(|section| {
            section
                .results
                .into_iter()
                .take(ROW_LIMIT)
                .map(|album| {
                    let year = if album.year.is_empty() {
                        None
                    } else {
                        Some(album.year)
                    };
                    AlbumRef::new(
                        album.album_id.get_raw(),
                        album.title,
                        artist,
                        year,
                        best_thumb(&album.thumbnails),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn fetch_playlist(
    inner: &Inner,
    playlist_id: &str,
    title: Option<String>,
    thumbnail: Option<String>,
) -> Result<PlaylistDetail, Error> {
    let items = match inner {
        Inner::Anonymous(client) => {
            client
                .get_playlist_tracks(PlaylistID::from_raw(playlist_id))
                .await?
        }
        Inner::Cookie(client) => {
            client
                .get_playlist_tracks(PlaylistID::from_raw(playlist_id))
                .await?
        }
        Inner::Oauth(client) => {
            client
                .get_playlist_tracks(PlaylistID::from_raw(playlist_id))
                .await?
        }
    };
    let tracks = items.into_iter().filter_map(track_from_playlist).collect();
    let summary = PlaylistRef::new(
        playlist_id,
        title.unwrap_or_else(|| "Playlist".to_owned()),
        None,
        thumbnail,
    );
    Ok(PlaylistDetail::new(summary, tracks))
}

async fn library_of<A: LoggedIn>(client: &YtMusic<A>) -> Result<Library, Error> {
    let playlists = client
        .get_library_playlists()
        .await?
        .into_iter()
        .map(playlist_from_library)
        .collect();
    let liked = match client
        .get_playlist_tracks(PlaylistID::from_raw(LIKED_PLAYLIST))
        .await
    {
        Ok(items) => (
            items.into_iter().filter_map(track_from_playlist).collect(),
            None,
        ),
        Err(error) => (Vec::new(), Some(error.to_string())),
    };
    Ok(Library::new(playlists, liked.0, liked.1))
}

fn track_from_song(song: SearchResultSong) -> Track {
    let album = song.album.as_ref().map(|album| album.name.clone());
    Track::new(
        song.video_id.get_raw(),
        song.title,
        song.artist,
        album,
        parse_clock(&song.duration),
        best_thumb(&song.thumbnails),
    )
}

fn track_from_album(
    song: AlbumSong,
    artist: &str,
    album: &str,
    thumbnail: Option<String>,
) -> Track {
    Track::new(
        song.video_id.get_raw(),
        song.title,
        artist,
        Some(album.to_owned()),
        parse_clock(&song.duration),
        thumbnail,
    )
}

fn track_from_artist_song(song: ArtistSong, thumbnail: Option<String>) -> Track {
    Track::new(
        song.video_id.get_raw(),
        song.title,
        join_names(song.artists.iter().map(|person| person.name.as_str())),
        Some(song.album.name),
        None,
        thumbnail,
    )
}

fn track_from_playlist(item: PlaylistItem) -> Option<Track> {
    match item {
        PlaylistItem::Song(song) if song.is_available => Some(track_from_playlist_song(song)),
        PlaylistItem::Video(video) if video.is_available => Some(track_from_playlist_video(video)),
        PlaylistItem::UploadSong(song) => Some(track_from_upload(song)),
        PlaylistItem::Song(_) | PlaylistItem::Video(_) | PlaylistItem::Episode(_) => None,
    }
}

fn track_from_playlist_song(song: PlaylistSong) -> Track {
    Track::new(
        song.video_id.get_raw(),
        song.title,
        join_names(song.artists.iter().map(|person| person.name.as_str())),
        Some(song.album.name),
        parse_clock(&song.duration),
        best_thumb(&song.thumbnails),
    )
}

fn track_from_playlist_video(video: PlaylistVideo) -> Track {
    Track::new(
        video.video_id.get_raw(),
        video.title,
        video.channel_name,
        None,
        parse_clock(&video.duration),
        best_thumb(&video.thumbnails),
    )
}

fn track_from_upload(song: PlaylistUploadSong) -> Track {
    Track::new(
        song.video_id.get_raw(),
        song.title,
        join_names(song.artists.iter().map(|person| person.name.as_str())),
        song.album.map(|album| album.name),
        parse_clock(&song.duration),
        best_thumb(&song.thumbnails),
    )
}

fn album_from_search(album: SearchResultAlbum) -> AlbumRef {
    let year = if album.year.is_empty() {
        None
    } else {
        Some(album.year)
    };
    AlbumRef::new(
        album.album_id.get_raw(),
        album.title,
        album.artist,
        year,
        best_thumb(&album.thumbnails),
    )
}

fn artist_from_search(artist: SearchResultArtist) -> ArtistRef {
    ArtistRef::new(
        artist.browse_id.get_raw(),
        artist.artist,
        best_thumb(&artist.thumbnails),
    )
}

fn playlist_from_library(playlist: LibraryPlaylist) -> PlaylistRef {
    let author = if playlist.author.is_empty() {
        None
    } else {
        Some(playlist.author)
    };
    PlaylistRef::new(
        playlist.playlist_id.get_raw(),
        playlist.title,
        author,
        best_thumb(&playlist.thumbnails),
    )
}

fn best_thumb(thumbs: &[Thumbnail]) -> Option<String> {
    thumbs
        .iter()
        .max_by_key(|thumb| thumb.width)
        .map(|thumb| thumb.url.clone())
}

fn join_names<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let mut joined = String::new();
    for name in names {
        if name.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push_str(", ");
        }
        joined.push_str(name);
    }
    if joined.is_empty() {
        "Unknown artist".to_owned()
    } else {
        joined
    }
}
