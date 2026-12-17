/// Failure from YouTube Music, stream resolution, or a saved session.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The InnerTube client returned an error.
    #[error("YouTube Music request failed: {0}")]
    Api(#[from] ytmapi_rs::Error),
    /// No player client produced a stream URL that googlevideo would serve.
    #[error("could not resolve audio for {video_id}: {detail}")]
    Stream { video_id: String, detail: String },
    /// `yt-dlp` is not installed. Earlier resolvers are still tried.
    #[error("yt-dlp is not installed")]
    YtDlpMissing,
    /// `yt-dlp` ran and failed.
    #[error("yt-dlp failed: {0}")]
    YtDlp(String),
    /// Library and liked songs need a signed-in session.
    #[error("sign in to use {feature}")]
    AuthRequired { feature: &'static str },
    /// The OAuth client id or secret was not configured.
    #[error(
        "set HALCYON_OAUTH_CLIENT_ID and HALCYON_OAUTH_CLIENT_SECRET, or paste a music.youtube.com cookie"
    )]
    OauthNotConfigured,
    /// A saved session file could not be used.
    #[error("saved session could not be read: {0}")]
    Session(String),
    /// An otherwise unclassified failure with a message safe to show.
    #[error("{0}")]
    Message(String),
}
