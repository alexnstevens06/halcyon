use std::time::Duration;

/// A playable YouTube Music track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    video_id: String,
    title: String,
    artist: String,
    album: Option<String>,
    duration: Option<Duration>,
    thumbnail: Option<String>,
}

impl Track {
    pub(crate) fn new(
        video_id: impl Into<String>,
        title: impl Into<String>,
        artist: impl Into<String>,
        album: Option<String>,
        duration: Option<Duration>,
        thumbnail: Option<String>,
    ) -> Self {
        Self {
            video_id: video_id.into(),
            title: title.into(),
            artist: artist.into(),
            album,
            duration,
            thumbnail,
        }
    }

    /// A track the listener named by video id, before metadata arrives.
    #[must_use]
    pub fn from_video_id(video_id: impl Into<String>) -> Self {
        let video_id = video_id.into();
        Self::new(video_id, "Video", "", None, None, None)
    }

    /// YouTube video id used for playback.
    #[must_use]
    pub fn video_id(&self) -> &str {
        &self.video_id
    }

    /// Track title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Primary artist credit.
    #[must_use]
    pub fn artist(&self) -> &str {
        &self.artist
    }

    /// Album title, when YouTube Music sent one.
    #[must_use]
    pub fn album(&self) -> Option<&str> {
        self.album.as_deref()
    }

    /// Duration parsed from the site's clock text.
    #[must_use]
    pub fn duration(&self) -> Option<Duration> {
        self.duration
    }

    /// Album-art URL. Larger thumbnails are preferred.
    #[must_use]
    pub fn thumbnail(&self) -> Option<&str> {
        self.thumbnail.as_deref()
    }
}

/// Album row in search or an artist page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumRef {
    id: String,
    title: String,
    artist: String,
    year: Option<String>,
    thumbnail: Option<String>,
}

impl AlbumRef {
    pub(crate) fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        artist: impl Into<String>,
        year: Option<String>,
        thumbnail: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            year,
            thumbnail,
        }
    }

    /// Browse id for [`crate::Music::album`].
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Album title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Album artist.
    #[must_use]
    pub fn artist(&self) -> &str {
        &self.artist
    }

    /// Release year, when present.
    #[must_use]
    pub fn year(&self) -> Option<&str> {
        self.year.as_deref()
    }

    /// Cover URL.
    #[must_use]
    pub fn thumbnail(&self) -> Option<&str> {
        self.thumbnail.as_deref()
    }
}

/// Album page, including its tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumDetail {
    album: AlbumRef,
    tracks: Vec<Track>,
}

impl AlbumDetail {
    pub(crate) fn new(album: AlbumRef, tracks: Vec<Track>) -> Self {
        Self { album, tracks }
    }

    /// Album metadata.
    #[must_use]
    pub fn album(&self) -> &AlbumRef {
        &self.album
    }

    /// Tracks in disc order.
    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }
}

/// Artist row in search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistRef {
    id: String,
    name: String,
    thumbnail: Option<String>,
}

impl ArtistRef {
    pub(crate) fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        thumbnail: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            thumbnail,
        }
    }

    /// Channel id for [`crate::Music::artist`].
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Artist name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Portrait URL.
    #[must_use]
    pub fn thumbnail(&self) -> Option<&str> {
        self.thumbnail.as_deref()
    }
}

/// Artist page: top songs plus albums and singles YouTube Music listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistDetail {
    artist: ArtistRef,
    songs: Vec<Track>,
    albums: Vec<AlbumRef>,
}

impl ArtistDetail {
    pub(crate) fn new(artist: ArtistRef, songs: Vec<Track>, albums: Vec<AlbumRef>) -> Self {
        Self {
            artist,
            songs,
            albums,
        }
    }

    /// Artist metadata.
    #[must_use]
    pub fn artist(&self) -> &ArtistRef {
        &self.artist
    }

    /// Songs from the artist's top releases.
    #[must_use]
    pub fn songs(&self) -> &[Track] {
        &self.songs
    }

    /// Albums and singles.
    #[must_use]
    pub fn albums(&self) -> &[AlbumRef] {
        &self.albums
    }
}

/// Playlist row in search or the signed-in library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistRef {
    id: String,
    title: String,
    author: Option<String>,
    thumbnail: Option<String>,
}

impl PlaylistRef {
    pub(crate) fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        author: Option<String>,
        thumbnail: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            author,
            thumbnail,
        }
    }

    /// Playlist id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Playlist title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Owner, when YouTube Music sent one.
    #[must_use]
    pub fn author(&self) -> Option<&str> {
        self.author.as_deref()
    }

    /// Cover URL.
    #[must_use]
    pub fn thumbnail(&self) -> Option<&str> {
        self.thumbnail.as_deref()
    }
}

/// Playlist page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistDetail {
    playlist: PlaylistRef,
    tracks: Vec<Track>,
}

impl PlaylistDetail {
    pub(crate) fn new(playlist: PlaylistRef, tracks: Vec<Track>) -> Self {
        Self { playlist, tracks }
    }

    /// Playlist metadata.
    #[must_use]
    pub fn playlist(&self) -> &PlaylistRef {
        &self.playlist
    }

    /// Playable items. Unavailable rows are omitted.
    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }
}

/// One search response, split the way the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPage {
    songs: Vec<Track>,
    albums: Vec<AlbumRef>,
    artists: Vec<ArtistRef>,
}

impl SearchPage {
    pub(crate) fn new(songs: Vec<Track>, albums: Vec<AlbumRef>, artists: Vec<ArtistRef>) -> Self {
        Self {
            songs,
            albums,
            artists,
        }
    }

    /// Song hits.
    #[must_use]
    pub fn songs(&self) -> &[Track] {
        &self.songs
    }

    /// Album hits.
    #[must_use]
    pub fn albums(&self) -> &[AlbumRef] {
        &self.albums
    }

    /// Artist hits.
    #[must_use]
    pub fn artists(&self) -> &[ArtistRef] {
        &self.artists
    }

    /// Whether every section was empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.songs.is_empty() && self.albums.is_empty() && self.artists.is_empty()
    }
}

/// Signed-in library: playlists plus liked songs when the request succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    playlists: Vec<PlaylistRef>,
    liked: Vec<Track>,
    liked_error: Option<String>,
}

impl Library {
    pub(crate) fn new(
        playlists: Vec<PlaylistRef>,
        liked: Vec<Track>,
        liked_error: Option<String>,
    ) -> Self {
        Self {
            playlists,
            liked,
            liked_error,
        }
    }

    /// Playlists saved to the account.
    #[must_use]
    pub fn playlists(&self) -> &[PlaylistRef] {
        &self.playlists
    }

    /// Liked songs. Empty when [`Self::liked_error`] is set.
    #[must_use]
    pub fn liked(&self) -> &[Track] {
        &self.liked
    }

    /// Why liked songs could not be loaded, if the playlist request failed.
    #[must_use]
    pub fn liked_error(&self) -> Option<&str> {
        self.liked_error.as_deref()
    }
}

/// Parse a YouTube Music duration such as `3:42` or `1:02:03`.
pub(crate) fn parse_clock(text: &str) -> Option<Duration> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut parts = text.split(':');
    let first = parts.next()?.parse::<u64>().ok()?;
    let second = parts.next()?.parse::<u64>().ok()?;
    let secs = match parts.next() {
        Some(third) => {
            if parts.next().is_some() {
                return None;
            }
            let third = third.parse::<u64>().ok()?;
            first
                .checked_mul(3600)?
                .checked_add(second.checked_mul(60)?)?
                .checked_add(third)?
        }
        None => first.checked_mul(60)?.checked_add(second)?,
    };
    Some(Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::parse_clock;
    use std::time::Duration;

    #[test]
    fn parses_minutes_and_hours() {
        assert_eq!(parse_clock("3:42"), Some(Duration::from_secs(222)));
        assert_eq!(parse_clock("1:02:03"), Some(Duration::from_secs(3723)));
        assert_eq!(parse_clock(""), None);
        assert_eq!(parse_clock("nope"), None);
        assert_eq!(parse_clock("1:2:3:4"), None);
    }
}
