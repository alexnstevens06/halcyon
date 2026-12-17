//! The Halcyon window.
//!
//! Ink, ivory, and amber on Instrument Sans and Instrument Serif. The layout
//! is a wordmark, a search field, the result list, and a transport that stays
//! put. Now playing is a second screen, not a second window.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{
    AnimationExt, Bounds, ClickEvent, Context, CursorStyle, FocusHandle, FontWeight, KeyDownEvent,
    MouseButton, MouseDownEvent, ObjectFit, Render, SharedString, Window, WindowBounds,
    WindowOptions, div, img, prelude::*, px, relative, rgb, size,
};
use mpris_server::PlaybackStatus;
use ytm::{
    Account, AlbumDetail, ArtistDetail, Library, PlaylistDetail, Resolver, SearchPage, Track,
};

use crate::audio::{AudioEngine, Playback};
use crate::mpris::{MediaBus, MediaEvent, Update};
use crate::worker::{Backend, Event, Job};

const INK: u32 = 0x0014_110e;
const RAISED: u32 = 0x001e_1a16;
const LINE: u32 = 0x002e_2924;
const IVORY: u32 = 0x00f3_eee6;
const MUTED: u32 = 0x00a3_988c;
const AMBER: u32 = 0x00e4_a15c;
const CLAY: u32 = 0x00c4_6b5a;

const SANS: &str = "Instrument Sans";
const SERIF: &str = "Instrument Serif";

const PAD: f32 = 28.0;
const CHROME: f32 = 92.0;

enum Screen {
    Home,
    Now,
    Account,
}

#[derive(Clone, Copy)]
enum Seek {
    Back,
    Forward,
}

#[derive(Clone, Copy)]
enum FieldState {
    Active,
    Idle,
}

enum Pane {
    Empty,
    Search(SearchPage),
    Album(AlbumDetail),
    Artist(ArtistDetail),
    Playlist(PlaylistDetail),
    Library(Library),
}

pub(crate) struct Halcyon {
    backend: Backend,
    audio: AudioEngine,
    bus: MediaBus,
    screen: Screen,
    pane: Pane,
    query: String,
    cookie: String,
    notice: String,
    oauth_url: String,
    oauth_code: String,
    account: Account,
    queue: Vec<Track>,
    index: usize,
    pending: Option<String>,
    prefetch_id: Option<String>,
    prefetched: Option<(String, ytm::AudioSource)>,
    retried: bool,
    volume: f32,
    art: HashMap<String, PathBuf>,
    root_focus: FocusHandle,
    search_focus: FocusHandle,
    cookie_focus: FocusHandle,
    generation: u64,
    did_focus: bool,
    ready: bool,
    position_sent: Instant,
    published_track: String,
}

impl Halcyon {
    pub(crate) fn new(session: PathBuf, art_dir: PathBuf, cx: &mut Context<'_, Self>) -> Self {
        let view = Self {
            backend: Backend::spawn(session, art_dir),
            audio: AudioEngine::spawn(),
            bus: MediaBus::spawn(),
            screen: Screen::Home,
            pane: Pane::Empty,
            query: String::new(),
            cookie: String::new(),
            notice: String::new(),
            oauth_url: String::new(),
            oauth_code: String::new(),
            account: Account::Anonymous,
            queue: Vec::new(),
            index: 0,
            pending: None,
            prefetch_id: None,
            prefetched: None,
            retried: false,
            volume: 0.85,
            art: HashMap::new(),
            root_focus: cx.focus_handle(),
            search_focus: cx.focus_handle(),
            cookie_focus: cx.focus_handle(),
            generation: 0,
            did_focus: false,
            ready: false,
            position_sent: Instant::now(),
            published_track: String::new(),
        };
        view.audio.set_volume(view.volume);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                if this.update(cx, Self::tick).is_err() {
                    break;
                }
            }
        })
        .detach();
        view
    }

    fn tick(&mut self, cx: &mut Context<'_, Self>) {
        for event in self.backend.poll() {
            self.on_backend(event);
        }
        for event in self.bus.poll() {
            self.on_media(&event);
        }
        self.follow_playback();
        self.publish_media();
        cx.notify();
    }

    fn on_backend(&mut self, event: Event) {
        match event {
            Event::Search(result) => match result {
                Ok(page) => {
                    self.collect_art_tracks(page.songs());
                    for album in page.albums() {
                        self.request_art(album.id(), album.thumbnail());
                    }
                    for artist in page.artists() {
                        self.request_art(artist.id(), artist.thumbnail());
                    }
                    self.notice = if page.is_empty() {
                        "Nothing matched.".to_owned()
                    } else {
                        String::new()
                    };
                    self.pane = Pane::Search(page);
                    self.screen = Screen::Home;
                }
                Err(error) => self.notice = error,
            },
            Event::Album(result) => match result {
                Ok(album) => {
                    self.request_art(album.album().id(), album.album().thumbnail());
                    self.collect_art_tracks(album.tracks());
                    self.pane = Pane::Album(album);
                    self.screen = Screen::Home;
                    self.notice.clear();
                }
                Err(error) => self.notice = error,
            },
            Event::Artist(result) => match result {
                Ok(artist) => {
                    self.request_art(artist.artist().id(), artist.artist().thumbnail());
                    self.collect_art_tracks(artist.songs());
                    for album in artist.albums() {
                        self.request_art(album.id(), album.thumbnail());
                    }
                    self.pane = Pane::Artist(artist);
                    self.screen = Screen::Home;
                    self.notice.clear();
                }
                Err(error) => self.notice = error,
            },
            Event::Playlist(result) => match result {
                Ok(playlist) => {
                    self.request_art(playlist.playlist().id(), playlist.playlist().thumbnail());
                    self.collect_art_tracks(playlist.tracks());
                    self.pane = Pane::Playlist(playlist);
                    self.screen = Screen::Home;
                    self.notice.clear();
                }
                Err(error) => self.notice = error,
            },
            Event::Library(result) => match result {
                Ok(library) => {
                    for playlist in library.playlists() {
                        self.request_art(playlist.id(), playlist.thumbnail());
                    }
                    self.collect_art_tracks(library.liked());
                    if let Some(error) = library.liked_error() {
                        self.notice = error.to_owned();
                    } else {
                        self.notice.clear();
                    }
                    self.pane = Pane::Library(library);
                    self.screen = Screen::Home;
                }
                Err(error) => self.notice = error,
            },
            Event::Account(account) => {
                self.account = account;
                self.notice = match account {
                    Account::Anonymous => "Signed out.".to_owned(),
                    Account::Cookie | Account::Oauth => "Signed in.".to_owned(),
                };
                self.screen = Screen::Home;
            }
            Event::Oauth(result) => match result {
                Ok(prompt) => {
                    self.oauth_url = prompt.url().to_owned();
                    self.oauth_code = prompt.user_code().to_owned();
                    self.notice = "Approve the device, then press Continue.".to_owned();
                    if let Err(error) = open::that(prompt.url()) {
                        log::warn!("open browser: {error}");
                    }
                }
                Err(error) => self.notice = error,
            },
            Event::OauthDone(result) => match result {
                Ok(account) => {
                    self.account = account;
                    self.notice = "Signed in.".to_owned();
                    self.screen = Screen::Home;
                }
                Err(error) => self.notice = error,
            },
            Event::Stream { video_id, result } => {
                if self.pending.as_deref() == Some(video_id.as_str()) {
                    match result {
                        Ok(source) => self.begin_playback(&source),
                        Err(error) => self.retry_resolve(&video_id, &error),
                    }
                    return;
                }
                if self.prefetch_id.as_deref() == Some(video_id.as_str()) {
                    self.prefetch_id = None;
                    if let Ok(source) = result
                        && self
                            .queue
                            .get(self.index + 1)
                            .is_some_and(|track| track.video_id() == video_id)
                    {
                        self.prefetched = Some((video_id, source));
                    }
                }
            }
            Event::Art { key, path } => {
                self.art.insert(key, path);
            }
            Event::Notice(message) => self.notice = message,
        }
    }

    fn on_media(&mut self, event: &MediaEvent) {
        match event {
            MediaEvent::Play => self.audio.resume(),
            MediaEvent::Pause => self.audio.pause(),
            MediaEvent::PlayPause => self.toggle_playback(),
            MediaEvent::Next => self.skip(1),
            MediaEvent::Previous => self.skip(-1),
            MediaEvent::SeekBy(offset) => {
                let position = self.audio.position().saturating_add(*offset);
                self.audio.seek(position);
            }
            MediaEvent::SetPosition(position) => self.audio.seek(*position),
            MediaEvent::Volume(volume) => {
                self.volume = *volume;
                self.audio.set_volume(*volume);
            }
        }
    }

    fn follow_playback(&mut self) {
        if self.audio.playback() == Playback::Failed
            && !self.retried
            && let Some(video_id) = self.pending.clone()
        {
            let error = self.audio.error();
            self.retry_resolve(&video_id, &error);
        }
        if self.audio.playback() == Playback::Ended {
            let samples = self.audio.samples_written();
            if samples > 4_000 && self.published_track != format!("ended:{samples}") {
                self.published_track = format!("ended:{samples}");
                self.skip(1);
            }
        }
    }

    fn publish_media(&mut self) {
        let status = match self.audio.playback() {
            Playback::Playing | Playback::Loading => PlaybackStatus::Playing,
            Playback::Paused => PlaybackStatus::Paused,
            Playback::Idle | Playback::Ended | Playback::Failed => PlaybackStatus::Stopped,
        };
        self.bus.publish(Update::Status(status));
        self.bus.publish(Update::Caps {
            next: self.index + 1 < self.queue.len(),
            previous: self.index > 0,
        });
        self.bus.publish(Update::Volume(self.volume));
        if self.position_sent.elapsed() > Duration::from_millis(500) {
            self.bus.publish(Update::Position(self.audio.position()));
            self.position_sent = Instant::now();
        }
        let snapshot = self.current().map(|track| {
            let key = track.video_id().to_owned();
            let art = self
                .art
                .get(&key)
                .map(|path| format!("file://{}", path.display()));
            (
                key,
                track.title().to_owned(),
                track.artist().to_owned(),
                track.album().unwrap_or("").to_owned(),
                art,
                track.duration().unwrap_or_else(|| self.audio.duration()),
            )
        });
        if let Some((key, title, artist, album, art, duration)) = snapshot
            && self.published_track != key
        {
            self.published_track = key;
            self.bus.publish(Update::Track {
                title,
                artist,
                album,
                art_url: art,
                duration,
            });
        }
    }

    fn current(&self) -> Option<&Track> {
        self.queue.get(self.index)
    }

    fn play_visible_first(&mut self) {
        let tracks = match &self.pane {
            Pane::Search(page) => page.songs().to_vec(),
            Pane::Album(album) => album.tracks().to_vec(),
            Pane::Artist(artist) => artist.songs().to_vec(),
            Pane::Playlist(playlist) => playlist.tracks().to_vec(),
            Pane::Library(library) => library.liked().to_vec(),
            Pane::Empty => Vec::new(),
        };
        self.play_list(tracks, 0);
    }

    fn play_list(&mut self, tracks: Vec<Track>, index: usize) {
        if tracks.is_empty() || index >= tracks.len() {
            return;
        }
        self.queue = tracks;
        self.index = index;
        self.start_current();
    }

    fn start_current(&mut self) {
        let Some(track) = self.queue.get(self.index).cloned() else {
            return;
        };
        let video_id = track.video_id().to_owned();
        self.pending = Some(video_id.clone());
        self.retried = false;
        self.published_track.clear();
        self.notice.clear();
        self.request_art(track.video_id(), track.thumbnail());
        if self
            .prefetched
            .as_ref()
            .is_some_and(|(id, _)| id == &video_id)
            && let Some((_, source)) = self.prefetched.take()
        {
            self.begin_playback(&source);
            return;
        }
        self.prefetched = None;
        self.backend.send(Job::Resolve {
            video_id,
            resolver: Resolver::Auto,
        });
    }

    fn begin_playback(&mut self, source: &ytm::AudioSource) {
        let duration = self.current().and_then(Track::duration);
        self.notice.clear();
        log::info!("stream via {}", source.via().label());
        self.audio.load(
            source.url().to_owned(),
            duration,
            source.cookie_header().map(str::to_owned),
        );
        self.queue_prefetch();
    }

    fn retry_resolve(&mut self, video_id: &str, error: &str) {
        if self.retried {
            self.notice = brief(error);
            return;
        }
        self.retried = true;
        self.notice = brief(error);
        self.backend.send(Job::Resolve {
            video_id: video_id.to_owned(),
            resolver: Resolver::Auto,
        });
    }

    fn queue_prefetch(&mut self) {
        let Some(track) = self.queue.get(self.index + 1) else {
            return;
        };
        let video_id = track.video_id().to_owned();
        if self
            .prefetched
            .as_ref()
            .is_some_and(|(id, _)| id == &video_id)
            || self.prefetch_id.as_deref() == Some(video_id.as_str())
        {
            return;
        }
        self.prefetch_id = Some(video_id.clone());
        self.backend.send(Job::Resolve {
            video_id,
            resolver: Resolver::Auto,
        });
    }

    fn skip(&mut self, delta: i32) {
        if self.queue.is_empty() {
            return;
        }
        let len = i32::try_from(self.queue.len()).unwrap_or(i32::MAX);
        let current = i32::try_from(self.index).unwrap_or(0);
        let next = current.saturating_add(delta);
        if next < 0 || next >= len {
            return;
        }
        self.index = usize::try_from(next).unwrap_or(0);
        self.start_current();
    }

    fn toggle_playback(&mut self) {
        match self.audio.playback() {
            Playback::Playing | Playback::Loading => self.audio.pause(),
            Playback::Paused => self.audio.resume(),
            Playback::Idle | Playback::Ended | Playback::Failed => {
                if self.current().is_some() {
                    self.start_current();
                }
            }
        }
    }

    fn nudge(&mut self, seconds: u64, direction: Seek) {
        let delta = Duration::from_secs(seconds);
        let position = match direction {
            Seek::Forward => self.audio.position().saturating_add(delta),
            Seek::Back => self.audio.position().saturating_sub(delta),
        };
        self.audio.seek(position);
    }

    fn change_volume(&mut self, delta: f32) {
        self.volume = (self.volume + delta).clamp(0.0, 1.0);
        self.audio.set_volume(self.volume);
    }

    fn seek_ratio(&mut self, ratio: f32) {
        let duration = self.audio.duration();
        if duration.is_zero() {
            if let Some(track) = self.current().and_then(Track::duration) {
                let millis = (track.as_secs_f32() * ratio).max(0.0);
                self.audio.seek(Duration::from_secs_f32(millis));
            }
            return;
        }
        let millis = duration.as_secs_f32() * ratio.clamp(0.0, 1.0);
        self.audio.seek(Duration::from_secs_f32(millis));
    }

    fn schedule_search(&mut self, cx: &mut Context<'_, Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let query = self.query.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(160))
                .await;
            let _ = this.update(cx, |this, _cx| {
                let trimmed = query.trim();
                let searchable = !trimmed.is_empty() && !video_id_query(trimmed);
                if this.generation == generation && searchable {
                    this.backend.send(Job::Search(query));
                }
            });
        })
        .detach();
    }

    fn request_art(&self, key: &str, url: Option<&str>) {
        let Some(url) = url else {
            return;
        };
        if self.art.contains_key(key) {
            return;
        }
        self.backend.send(Job::CacheArt {
            key: key.to_owned(),
            url: url.to_owned(),
        });
    }

    fn collect_art_tracks(&self, tracks: &[Track]) {
        for track in tracks {
            self.request_art(track.video_id(), track.thumbnail());
        }
    }

    fn art_path(&self, key: &str) -> Option<&Path> {
        self.art.get(key).map(PathBuf::as_path)
    }

    fn mark_ready(&mut self) {
        if self.ready {
            return;
        }
        self.ready = true;
        if let Ok(path) = std::env::var("HALCYON_READY_FILE") {
            let _ = std::fs::write(path, "ready\n");
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        let typing = self.search_focus.is_focused(window) || self.cookie_focus.is_focused(window);
        if typing {
            self.type_field(event, window, cx);
            return;
        }
        match event.keystroke.key.as_str() {
            "space" => self.toggle_playback(),
            "left" => self.nudge(5, Seek::Back),
            "right" => self.nudge(5, Seek::Forward),
            "up" => self.change_volume(0.05),
            "down" => self.change_volume(-0.05),
            "n" => self.skip(1),
            "p" => self.skip(-1),
            "enter" => self.play_visible_first(),
            "escape" => self.screen = Screen::Home,
            "/" => window.focus(&self.search_focus, cx),
            _ => {}
        }
    }

    fn type_field(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let search = !matches!(self.screen, Screen::Account);
        match event.keystroke.key.as_str() {
            "backspace" => {
                if search {
                    self.query.pop();
                    self.schedule_search(cx);
                } else {
                    self.cookie.pop();
                }
            }
            "enter" => {
                if search {
                    let query = self.query.trim().to_owned();
                    if video_id_query(&query) {
                        self.play_list(vec![Track::from_video_id(query)], 0);
                    } else if !query.is_empty() {
                        self.backend.send(Job::Search(query));
                    }
                } else {
                    self.submit_cookie();
                }
            }
            "escape" => {
                self.screen = Screen::Home;
                window.focus(&self.root_focus, cx);
            }
            _ => {
                if let Some(ch) = event.keystroke.key_char.as_deref()
                    && ch.chars().count() == 1
                    && !event.keystroke.modifiers.control
                {
                    if search {
                        self.query.push_str(ch);
                        self.schedule_search(cx);
                    } else {
                        self.cookie.push_str(ch);
                    }
                }
            }
        }
    }

    fn submit_cookie(&mut self) {
        let text = self.cookie.trim();
        if text.is_empty() {
            self.notice = "Paste a cookie, or a path to a cookie file.".to_owned();
            return;
        }
        let payload = read_cookie_input(text);
        self.backend.send(Job::SignInCookie(payload));
        self.notice = "Checking the cookie…".to_owned();
    }

    fn seek_click(&mut self, event: &MouseDownEvent, window: &Window) {
        let width = f32::from(window.bounds().size.width);
        let x = f32::from(event.position.x);
        let usable = (width - PAD * 2.0).max(1.0);
        let ratio = ((x - PAD) / usable).clamp(0.0, 1.0);
        self.seek_ratio(ratio);
    }
}

impl Render for Halcyon {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.mark_ready();
        if !self.did_focus {
            self.did_focus = true;
            window.focus(&self.root_focus, cx);
        }
        let search_focused = self.search_focus.is_focused(window);
        div()
            .id("root")
            .track_focus(&self.root_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key(event, window, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(INK))
            .text_color(rgb(IVORY))
            .font_family(SANS)
            .font_features(gpui::FontFeatures(std::sync::Arc::new(vec![
                ("kern".into(), 1),
                ("liga".into(), 1),
            ])))
            .child(self.header(cx))
            .child(self.body(
                &if search_focused {
                    FieldState::Active
                } else {
                    FieldState::Idle
                },
                cx,
            ))
            .child(self.transport(window, cx))
    }
}

impl Halcyon {
    fn header(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        div()
            .px(px(PAD))
            .pt(px(22.))
            .pb(px(8.))
            .flex()
            .items_end()
            .justify_between()
            .child(
                div().child(
                    div()
                        .font_family(SERIF)
                        .text_size(px(34.))
                        .line_height(px(38.))
                        .child("Halcyon"),
                )
                .child(
                    div()
                        .pt(px(2.))
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .child("space play    ← → seek    ↑ ↓ volume    n p skip    / search    esc back"),
                ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(18.))
                    .items_center()
                    .child(word(
                        "library",
                        "Library",
                        cx.listener(|this, _: &ClickEvent, _, _| {
                            this.backend.send(Job::Library);
                            this.notice = "Opening the library…".to_owned();
                        }),
                    ))
                    .child(word(
                        "account",
                        account_label(self.account),
                        cx.listener(|this, _: &ClickEvent, _, _| {
                            this.screen = Screen::Account;
                        }),
                    )),
            )
    }

    fn body(&self, search_field: &FieldState, cx: &Context<'_, Self>) -> impl IntoElement {
        let mut column = div()
            .id("body")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .px(px(PAD))
            .pb(px(12.));
        match self.screen {
            Screen::Now => column = column.child(self.now_playing(cx)),
            Screen::Account => column = column.child(self.account_screen(cx)),
            Screen::Home => {
                column = column.child(self.search_field(search_field, cx));
                if !self.notice.is_empty() {
                    column = column.child(
                        div()
                            .pt(px(10.))
                            .text_size(px(13.))
                            .text_color(rgb(CLAY))
                            .child(self.notice.clone()),
                    );
                }
                column = column.child(self.pane_view(cx));
            }
        }
        column
    }

    fn search_field(&self, state: &FieldState, cx: &Context<'_, Self>) -> impl IntoElement {
        let focused = matches!(state, FieldState::Active);
        let border = if focused { AMBER } else { LINE };
        let shown = if self.query.is_empty() && !focused {
            "Search songs, albums, artists".to_owned()
        } else if focused {
            format!("{}|", self.query)
        } else {
            self.query.clone()
        };
        let color = if self.query.is_empty() && !focused {
            MUTED
        } else {
            IVORY
        };
        div()
            .id("search")
            .track_focus(&self.search_focus)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                window.focus(&this.search_focus, cx);
            }))
            .mt(px(8.))
            .px(px(14.))
            .py(px(12.))
            .border_1()
            .border_color(rgb(border))
            .rounded(px(10.))
            .bg(rgb(RAISED))
            .cursor(CursorStyle::IBeam)
            .text_size(px(16.))
            .text_color(rgb(color))
            .child(shown)
    }

    fn pane_view(&self, cx: &Context<'_, Self>) -> gpui::Div {
        let mut column = div();
        match &self.pane {
            Pane::Empty => column = column.pt(px(36.)).child(empty_state()),
            Pane::Search(page) => column = column.child(self.search_page(page, cx)),
            Pane::Album(album) => column = column.child(self.album_page(album, cx)),
            Pane::Artist(artist) => column = column.child(self.artist_page(artist, cx)),
            Pane::Playlist(playlist) => column = column.child(self.playlist_page(playlist, cx)),
            Pane::Library(library) => column = column.child(self.library_page(library, cx)),
        }
        column
    }

    fn search_page(&self, page: &SearchPage, cx: &Context<'_, Self>) -> impl IntoElement {
        let mut column = div().pt(px(22.));
        if !page.songs().is_empty() {
            column = column
                .child(section_label("Songs"))
                .child(self.track_list(page.songs(), cx));
        }
        if !page.albums().is_empty() {
            column = column
                .child(section_label("Albums"))
                .child(self.album_list(page.albums(), cx));
        }
        if !page.artists().is_empty() {
            column = column
                .child(section_label("Artists"))
                .child(self.artist_list(page.artists(), cx));
        }
        column
    }

    fn album_page(&self, album: &AlbumDetail, cx: &Context<'_, Self>) -> impl IntoElement {
        div()
            .pt(px(18.))
            .child(self.detail_head(
                album.album().id(),
                album.album().title(),
                album.album().artist(),
                album.album().year().unwrap_or(""),
            ))
            .child(self.track_list(album.tracks(), cx))
    }

    fn artist_page(&self, artist: &ArtistDetail, cx: &Context<'_, Self>) -> impl IntoElement {
        let mut column = div().pt(px(18.)).child(self.detail_head(
            artist.artist().id(),
            artist.artist().name(),
            "Artist",
            "",
        ));
        if !artist.songs().is_empty() {
            column = column
                .child(section_label("Songs"))
                .child(self.track_list(artist.songs(), cx));
        }
        if !artist.albums().is_empty() {
            column = column
                .child(section_label("Albums"))
                .child(self.album_list(artist.albums(), cx));
        }
        column
    }

    fn playlist_page(&self, playlist: &PlaylistDetail, cx: &Context<'_, Self>) -> impl IntoElement {
        div()
            .pt(px(18.))
            .child(self.detail_head(
                playlist.playlist().id(),
                playlist.playlist().title(),
                playlist.playlist().author().unwrap_or("Playlist"),
                "",
            ))
            .child(self.track_list(playlist.tracks(), cx))
    }

    fn library_page(&self, library: &Library, cx: &Context<'_, Self>) -> impl IntoElement {
        let mut column = div().pt(px(18.));
        if !library.liked().is_empty() {
            column = column
                .child(section_label("Liked songs"))
                .child(self.track_list(library.liked(), cx));
        }
        if !library.playlists().is_empty() {
            column = column.child(section_label("Playlists"));
            for playlist in library.playlists() {
                let id = playlist.id().to_owned();
                let title = playlist.title().to_owned();
                let thumb = playlist.thumbnail().map(str::to_owned);
                let row_id = format!("pl-{id}");
                let letter = initial(playlist.title());
                column = column.child(row(
                    &Line {
                        id: &row_id,
                        art: self.art_path(&id),
                        letter: &letter,
                        title: playlist.title(),
                        subtitle: playlist.author().unwrap_or("Playlist"),
                        trailing: "",
                    },
                    cx.listener(move |this, _: &ClickEvent, _, _| {
                        this.backend.send(Job::Playlist {
                            id: id.clone(),
                            title: title.clone(),
                            thumbnail: thumb.clone(),
                        });
                    }),
                ));
            }
        }
        column
    }

    fn detail_head(
        &self,
        art_key: &str,
        title: &str,
        subtitle: &str,
        meta: &str,
    ) -> impl IntoElement {
        div()
            .flex()
            .gap(px(18.))
            .items_end()
            .pb(px(18.))
            .child(cover(self.art_path(art_key), &initial(title), 132.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .font_family(SERIF)
                            .text_size(px(36.))
                            .child(title.to_owned()),
                    )
                    .child(
                        div()
                            .text_size(px(14.))
                            .text_color(rgb(MUTED))
                            .child(format!("{subtitle}  {meta}").trim().to_owned()),
                    ),
            )
    }

    fn track_list(&self, tracks: &[Track], cx: &Context<'_, Self>) -> impl IntoElement {
        let mut list = div();
        for (index, track) in tracks.iter().enumerate() {
            let owned = tracks.to_vec();
            let title = track.title().to_owned();
            let artist = track.artist().to_owned();
            let duration = track.duration().map(clock).unwrap_or_default();
            let row_id = format!("t-{index}-{}", track.video_id());
            let letter = initial(&title);
            list = list.child(row(
                &Line {
                    id: &row_id,
                    art: self.art_path(track.video_id()),
                    letter: &letter,
                    title: &title,
                    subtitle: &artist,
                    trailing: &duration,
                },
                cx.listener(move |this, _: &ClickEvent, _, _| {
                    this.play_list(owned.clone(), index);
                }),
            ));
        }
        list
    }

    fn album_list(&self, albums: &[ytm::AlbumRef], cx: &Context<'_, Self>) -> impl IntoElement {
        let mut list = div().flex().flex_wrap().gap(px(14.));
        for album in albums {
            let id = album.id().to_owned();
            list = list.child(
                div()
                    .id(SharedString::from(format!("al-{}", album.id())))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                        this.backend.send(Job::Album(id.clone()));
                    }))
                    .cursor(CursorStyle::PointingHand)
                    .w(px(148.))
                    .child(cover(
                        self.art_path(album.id()),
                        &initial(album.title()),
                        148.,
                    ))
                    .child(
                        div()
                            .pt(px(8.))
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(album.title().to_owned()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .child(album.artist().to_owned()),
                    ),
            );
        }
        list
    }

    fn artist_list(&self, artists: &[ytm::ArtistRef], cx: &Context<'_, Self>) -> impl IntoElement {
        let mut list = div().flex().flex_wrap().gap(px(14.));
        for artist in artists {
            let id = artist.id().to_owned();
            list = list.child(
                div()
                    .id(SharedString::from(format!("ar-{}", artist.id())))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                        this.backend.send(Job::Artist(id.clone()));
                    }))
                    .cursor(CursorStyle::PointingHand)
                    .w(px(120.))
                    .child(cover(
                        self.art_path(artist.id()),
                        &initial(artist.name()),
                        120.,
                    ))
                    .child(
                        div()
                            .pt(px(8.))
                            .text_size(px(14.))
                            .child(artist.name().to_owned()),
                    ),
            );
        }
        list
    }

    fn now_playing(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        let title = self.current().map_or("Nothing playing", Track::title);
        let artist = self.current().map_or("", Track::artist);
        let album = self.current().and_then(Track::album).unwrap_or("");
        let key = self.current().map_or("", Track::video_id);
        let position = clock(self.audio.position());
        let duration = self
            .current()
            .and_then(Track::duration)
            .unwrap_or_else(|| self.audio.duration());
        div()
            .pt(px(12.))
            .flex()
            .flex_col()
            .items_center()
            .child(
                cover(self.art_path(key), &initial(title), 400.).with_animation(
                    SharedString::from(format!("art-{key}")),
                    gpui::Animation::new(Duration::from_millis(340))
                        .with_easing(gpui::ease_out_quint()),
                    |tile, time| tile.opacity(0.4 + 0.6 * time),
                ),
            )
            .child(
                div()
                    .pt(px(22.))
                    .font_family(SERIF)
                    .text_size(px(44.))
                    .line_height(px(48.))
                    .child(title.to_owned()),
            )
            .child(
                div()
                    .pt(px(4.))
                    .text_size(px(16.))
                    .text_color(rgb(MUTED))
                    .child(format!("{artist}    {album}")),
            )
            .child(
                div()
                    .pt(px(14.))
                    .text_size(px(13.))
                    .text_color(rgb(AMBER))
                    .child(format!("{position}   /   {}", clock(duration))),
            )
            .child(self.queue_list(cx))
    }

    fn queue_list(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        let mut list = div().w_full().pt(px(28.));
        if self.queue.len() > 1 {
            list = list.child(section_label("Queue"));
            for (index, track) in self.queue.iter().enumerate() {
                let mark = if index == self.index { "●" } else { "" };
                let row_id = format!("q-{index}-{}", track.video_id());
                list = list.child(
                    div()
                        .id(SharedString::from(row_id))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                            this.index = index;
                            this.start_current();
                        }))
                        .cursor(CursorStyle::PointingHand)
                        .h(px(36.))
                        .px(px(8.))
                        .rounded(px(8.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(14.))
                        .text_color(rgb(if index == self.index { IVORY } else { MUTED }))
                        .hover(|style| style.bg(rgb(RAISED)))
                        .child(format!("{mark}  {}", track.title()))
                        .child(track.artist().to_owned()),
                );
            }
        }
        list
    }

    fn account_screen(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        div()
            .pt(px(18.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .max_w(px(560.))
            .child(
                div()
                    .font_family(SERIF)
                    .text_size(px(32.))
                    .child("Sign in"),
            )
            .child(
                div()
                    .text_size(px(15.))
                    .text_color(rgb(MUTED))
                    .child(
                        "Search and playback work without an account. Paste the Cookie header from music.youtube.com, or the path of a cookie file, to open your library.",
                    ),
            )
            .child(self.cookie_field(cx))
            .child(
                div().flex().gap(px(16.)).child(word(
                    "save-cookie",
                    "Save cookie",
                    cx.listener(|this, _: &ClickEvent, _, _| this.submit_cookie()),
                )).child(word(
                    "oauth",
                    "Google device sign-in",
                    cx.listener(|this, _: &ClickEvent, _, _| {
                        this.backend.send(Job::BeginOauth);
                        this.notice = "Asking Google for a device code…".to_owned();
                    }),
                )).child(word(
                    "continue-oauth",
                    "Continue",
                    cx.listener(|this, _: &ClickEvent, _, _| {
                        this.backend.send(Job::FinishOauth);
                    }),
                )).child(word(
                    "sign-out",
                    "Sign out",
                    cx.listener(|this, _: &ClickEvent, _, _| {
                        this.backend.send(Job::SignOut);
                    }),
                )),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(rgb(MUTED))
                    .child(if self.oauth_code.is_empty() {
                        self.notice.clone()
                    } else {
                        format!("Code {}   {}", self.oauth_code, self.oauth_url)
                    }),
            )
    }

    fn cookie_field(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        let shown = if self.cookie.is_empty() {
            "Cookie header, or /path/to/cookies.txt".to_owned()
        } else {
            mask_secret(&self.cookie)
        };
        div()
            .id("cookie")
            .track_focus(&self.cookie_focus)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.screen = Screen::Account;
                window.focus(&this.cookie_focus, cx);
            }))
            .px(px(14.))
            .py(px(12.))
            .border_1()
            .border_color(rgb(LINE))
            .rounded(px(10.))
            .bg(rgb(RAISED))
            .cursor(CursorStyle::IBeam)
            .text_color(rgb(if self.cookie.is_empty() { MUTED } else { IVORY }))
            .child(shown)
    }

    fn transport(&self, window: &Window, cx: &Context<'_, Self>) -> impl IntoElement {
        let title = self.current().map_or("Not playing", Track::title);
        let artist = self.current().map_or(" ", Track::artist);
        let key = self.current().map_or("", Track::video_id);
        let duration = self
            .current()
            .and_then(Track::duration)
            .unwrap_or_else(|| self.audio.duration());
        let ratio = if duration.is_zero() {
            0.0
        } else {
            self.audio.position().as_secs_f32() / duration.as_secs_f32()
        };
        let verb = match self.audio.playback() {
            Playback::Playing | Playback::Loading => "Pause",
            Playback::Paused | Playback::Idle | Playback::Ended | Playback::Failed => "Play",
        };
        let _ = window;
        div()
            .h(px(CHROME))
            .border_t_1()
            .border_color(rgb(LINE))
            .bg(rgb(INK))
            .flex()
            .flex_col()
            .child(
                div()
                    .id("seek")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, _| {
                            this.seek_click(event, window);
                        }),
                    )
                    .h(px(16.))
                    .px(px(PAD))
                    .flex()
                    .items_center()
                    .cursor(CursorStyle::PointingHand)
                    .child(
                        div().w_full().with_spring(
                            "level",
                            gpui::SpringAnimation::new(gpui::SpringConfig::new(340.0, 30.0, 1.0))
                                .to(ratio),
                            |bar, value| bar.child(progress(value)),
                        ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .px(px(PAD))
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(cover(self.art_path(key), &initial(title), 48.))
                    .child(
                        div()
                            .id("open-now")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                                this.screen = Screen::Now;
                            }))
                            .cursor(CursorStyle::PointingHand)
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(title.to_owned()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(MUTED))
                                    .child(artist.to_owned()),
                            ),
                    )
                    .child(word(
                        "prev",
                        "Prev",
                        cx.listener(|this, _: &ClickEvent, _, _| this.skip(-1)),
                    ))
                    .child(word(
                        "play",
                        verb,
                        cx.listener(|this, _: &ClickEvent, _, _| this.toggle_playback()),
                    ))
                    .child(word(
                        "next",
                        "Next",
                        cx.listener(|this, _: &ClickEvent, _, _| this.skip(1)),
                    ))
                    .child(word(
                        "softer",
                        "Softer",
                        cx.listener(|this, _: &ClickEvent, _, _| this.change_volume(-0.08)),
                    ))
                    .child(word(
                        "louder",
                        "Louder",
                        cx.listener(|this, _: &ClickEvent, _, _| this.change_volume(0.08)),
                    ))
                    .child(
                        div()
                            .w(px(36.))
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .child(format!("{:.0}", self.volume * 100.0)),
                    ),
            )
    }
}

fn word(
    id: &str,
    label: &str,
    click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(SharedString::from(id.to_owned()))
        .on_click(click)
        .cursor(CursorStyle::PointingHand)
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(IVORY))
        .hover(|style| style.text_color(rgb(AMBER)))
        .child(label.to_owned())
}

struct Line<'a> {
    id: &'a str,
    art: Option<&'a Path>,
    letter: &'a str,
    title: &'a str,
    subtitle: &'a str,
    trailing: &'a str,
}

fn row(
    line: &Line<'_>,
    click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(SharedString::from(line.id.to_owned()))
        .on_click(click)
        .cursor(CursorStyle::PointingHand)
        .h(px(58.))
        .px(px(8.))
        .rounded(px(8.))
        .flex()
        .items_center()
        .gap(px(12.))
        .hover(|style| style.bg(rgb(RAISED)))
        .child(cover(line.art, line.letter, 42.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(line.title.to_owned()),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .child(line.subtitle.to_owned()),
                ),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(MUTED))
                .child(line.trailing.to_owned()),
        )
}

fn empty_state() -> impl IntoElement {
    div()
        .child(
            div()
                .font_family(SERIF)
                .italic()
                .text_size(px(28.))
                .text_color(rgb(MUTED))
                .child("A quiet room for the song you meant to play."),
        )
        .child(
            div()
                .pt(px(10.))
                .text_size(px(13.))
                .text_color(rgb(MUTED))
                .child("Press / to search. Enter plays the first song."),
        )
}

fn section_label(title: &str) -> impl IntoElement {
    div()
        .pt(px(16.))
        .pb(px(8.))
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(AMBER))
        .child(title.to_owned())
}

fn cover(path: Option<&Path>, letter: &str, side: f32) -> gpui::Div {
    let tile = div()
        .w(px(side))
        .h(px(side))
        .rounded(px(8.))
        .overflow_hidden()
        .bg(rgb(LINE))
        .flex()
        .items_center()
        .justify_center();
    if let Some(path) = path {
        tile.child(img(path).size_full().object_fit(ObjectFit::Cover))
    } else {
        tile.child(
            div()
                .font_family(SERIF)
                .text_size(px((side * 0.38).clamp(14.0, 72.0)))
                .text_color(rgb(AMBER))
                .child(letter.to_owned()),
        )
    }
}

fn progress(ratio: f32) -> impl IntoElement {
    div()
        .h(px(3.))
        .w_full()
        .rounded(px(2.))
        .bg(rgb(LINE))
        .child(
            div()
                .h(px(3.))
                .w(relative(ratio.clamp(0.0, 1.0)))
                .rounded(px(2.))
                .bg(rgb(AMBER)),
        )
}

fn video_id_query(query: &str) -> bool {
    query.len() == 11
        && query
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn brief(message: &str) -> String {
    let line = message.lines().next().unwrap_or(message);
    line.chars().take(160).collect()
}

fn account_label(account: Account) -> &'static str {
    match account {
        Account::Anonymous => "Sign in",
        Account::Cookie => "Cookie",
        Account::Oauth => "Google",
    }
}

fn initial(text: &str) -> String {
    text.chars()
        .next()
        .map_or_else(|| "·".to_owned(), |ch| ch.to_uppercase().to_string())
}

fn clock(duration: Duration) -> String {
    let total = duration.as_secs();
    let minutes = total / 60;
    let seconds = total % 60;
    if minutes >= 60 {
        format!("{}:{:02}:{seconds:02}", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn mask_secret(value: &str) -> String {
    if value.starts_with('/') || value.starts_with('~') {
        value.to_owned()
    } else if value.chars().count() <= 8 {
        "•".repeat(value.chars().count())
    } else {
        format!("••••  {} characters", value.chars().count())
    }
}

fn read_cookie_input(text: &str) -> String {
    let path = if let Some(rest) = text.strip_prefix('~') {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(rest.trim_start_matches('/')))
    } else if text.starts_with('/') {
        Some(PathBuf::from(text))
    } else {
        None
    };
    if let Some(path) = path.filter(|path| path.is_file()) {
        std::fs::read_to_string(path).unwrap_or_else(|_| text.to_owned())
    } else {
        text.to_owned()
    }
}

/// Open the window and run until it closes.
pub(crate) fn run() {
    install_fonts_and_open();
}

fn install_fonts_and_open() {
    let (session, art) = storage_paths();
    gpui_platform::application()
        .with_quit_mode(gpui::QuitMode::LastWindowClosed)
        .run(move |cx| {
            let fonts: Vec<std::borrow::Cow<'static, [u8]>> = vec![
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../assets/fonts/InstrumentSans-Regular.ttf"
                )),
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../assets/fonts/InstrumentSans-Medium.ttf"
                )),
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../assets/fonts/InstrumentSans-SemiBold.ttf"
                )),
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../assets/fonts/InstrumentSerif-Regular.ttf"
                )),
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../assets/fonts/InstrumentSerif-Italic.ttf"
                )),
            ];
            if let Err(error) = cx.text_system().add_fonts(fonts) {
                log::warn!("fonts: {error}");
            }
            let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("Halcyon".into()),
                        ..Default::default()
                    }),
                    app_id: Some("halcyon".into()),
                    ..Default::default()
                },
                move |_window, cx| cx.new(|cx| Halcyon::new(session, art, cx)),
            )
            .detach_and_log_err(cx);
        });
}

pub(crate) fn session_file() -> PathBuf {
    storage_paths().0
}

fn storage_paths() -> (PathBuf, PathBuf) {
    match directories::ProjectDirs::from("app", "Halcyon", "Halcyon") {
        Some(dirs) => (
            dirs.config_dir().join("session.json"),
            dirs.cache_dir().join("art"),
        ),
        None => (PathBuf::from("session.json"), PathBuf::from("art")),
    }
}
