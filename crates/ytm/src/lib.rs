//! YouTube Music access for Halcyon.
//!
//! Search, albums, artists, playlists, and optional sign-in go through
//! [`ytmapi_rs`]. Audio URLs come from a direct InnerTube player request
//! first, then `rusty_ytdl`, then `yt-dlp`. A googlevideo 403 drops that URL
//! and the next client is tried. The UI depends only on this crate, so it
//! can be swapped without rewriting the client.

mod error;
mod model;
mod music;
mod stream;

pub use error::Error;
pub use model::{
    AlbumDetail, AlbumRef, ArtistDetail, ArtistRef, Library, PlaylistDetail, PlaylistRef,
    SearchPage, Track,
};
pub use music::{Account, Music, OauthPrompt};
pub use stream::{
    AudioSource, Resolver, StreamAuth, StreamVia, audio_url, audio_url_authed, audio_url_with,
};
