use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::widgets::{ListState, TableState};
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;

use crate::audio::AudioReader;
use crate::config::AppConfig;
use crate::images::ImageCache;
use crate::lyrics::{LyricsCache, ParsedLyrics};
use crate::metadata::{AlbumMeta, ArtistMeta, MetadataState};
use crate::mopidy::Client;
use crate::mopidy::models::{
    AudioFormat, LibRef, Modes, PlayState, PlaybackSnapshot, Playlist, TlTrack, Track,
};
use crate::ui::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverFitMode {
    /// Preserve aspect ratio — may leave empty space on one axis.
    Fit,
    /// Fill the area, cropping the image as needed.
    Crop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisStyle {
    /// Vertical bars per FFT band, anchored at the panel base.
    Bars,
    /// Bars mirrored above and below a horizontal centre axis.
    Mirror,
    /// FFT bars rendered with braille sub-pixels (2× horizontal, 4× vertical).
    Dots,
    /// Raw PCM waveform plotted around the centre axis.
    Wave,
    /// Stereo VU meter: one horizontal level bar per channel with peak hold.
    Vu,
    /// Stereo VU meter as two analog dials with a needle each.
    Needle,
}

/// Where the visualizer gets its picture from. Switched with `V`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisSource {
    /// Audio analysed here: goodies' WebSocket feed or an `audio_*` source
    /// (synthesised when there is none).
    Builtin,
    /// Levels and bands worked out on the server by mopivu.
    Mopivu,
}

impl VisSource {
    pub fn from_config(s: Option<&str>) -> Self {
        match s.map(|x| x.trim().to_ascii_lowercase()).as_deref() {
            Some("mopivu") | Some("mpdvu") => Self::Mopivu,
            _ => Self::Builtin,
        }
    }
}

impl VisStyle {
    pub fn from_config(s: Option<&str>) -> Self {
        match s.map(|x| x.trim().to_ascii_lowercase()).as_deref() {
            Some("mirror") => Self::Mirror,
            Some("dots") | Some("braille") => Self::Dots,
            Some("wave") | Some("waveform") | Some("scope") => Self::Wave,
            Some("vu") | Some("vumeter") | Some("meter") => Self::Vu,
            Some("needle") | Some("analog") | Some("dial") => Self::Needle,
            _ => Self::Bars,
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Bars => Self::Mirror,
            Self::Mirror => Self::Dots,
            Self::Dots => Self::Wave,
            Self::Wave => Self::Vu,
            Self::Vu => Self::Needle,
            Self::Needle => Self::Bars,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bars => "bars",
            Self::Mirror => "mirror",
            Self::Dots => "dots",
            Self::Wave => "wave",
            Self::Vu => "vu",
            Self::Needle => "needle",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Library,
    Albums,
    Queue,
    NowPlaying,
    Search,
    Playlists,
    Goodies,
    Info,
    Help,
}

impl View {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            View::Library => "Library",
            View::Albums => "Albums",
            View::Queue => "Queue",
            View::NowPlaying => "Now Playing",
            View::Search => "Search",
            View::Playlists => "Playlists",
            View::Goodies => "Stats",
            View::Info => "Info",
            View::Help => "Help",
        }
    }
}

#[derive(Default)]
pub struct LibraryState {
    /// Current browse path: each entry is (uri, display name).
    pub crumbs: Vec<(Option<String>, String)>,
    pub entries: Vec<LibRef>,
    pub entries_state: ListState,
    /// When entries[selected].kind == "album" we eagerly load tracks here.
    pub album_tracks: Option<Vec<Track>>,
    pub album_tracks_state: ListState,
    pub focus: LibraryFocus,
    pub loading: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LibraryFocus {
    #[default]
    Entries,
    Tracks,
}

#[derive(Default)]
pub struct QueueState {
    pub table: TableState,
}

/// Eight tag-style fields we expose in the search form. Mirrors the
/// ncmpcpp "Search engine" layout but trimmed to what Mopidy backends
/// actually populate in practice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchField {
    Any,
    Artist,
    AlbumArtist,
    Album,
    Title,
    Genre,
    Date,
    Comment,
}

impl SearchField {
    pub const ALL: [SearchField; 8] = [
        SearchField::Any,
        SearchField::Artist,
        SearchField::AlbumArtist,
        SearchField::Album,
        SearchField::Title,
        SearchField::Genre,
        SearchField::Date,
        SearchField::Comment,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SearchField::Any => "Any",
            SearchField::Artist => "Artist",
            SearchField::AlbumArtist => "Album Artist",
            SearchField::Album => "Album",
            SearchField::Title => "Title",
            SearchField::Genre => "Genre",
            SearchField::Date => "Date",
            SearchField::Comment => "Comment",
        }
    }

    /// Mopidy `core.library.search` query key for this field.
    pub fn mopidy_key(self) -> &'static str {
        match self {
            SearchField::Any => "any",
            SearchField::Artist => "artist",
            SearchField::AlbumArtist => "albumartist",
            SearchField::Album => "album",
            SearchField::Title => "track_name",
            SearchField::Genre => "genre",
            SearchField::Date => "date",
            SearchField::Comment => "comment",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFocus {
    /// Index into `SearchField::ALL`.
    Field(usize),
    /// 0 = Local, 1 = Tidal.
    Source(usize),
    SearchBtn,
    ResetBtn,
    Results,
    /// The track list of the detail panel (next to the results).
    Detail,
}

impl Default for SearchFocus {
    fn default() -> Self { SearchFocus::Field(0) }
}

pub struct SearchForm {
    pub values: [String; 8],
    pub local: bool,
    pub tidal: bool,
}

impl Default for SearchForm {
    fn default() -> Self {
        Self { values: Default::default(), local: true, tidal: true }
    }
}

impl SearchForm {
    pub fn get(&self, f: SearchField) -> &str {
        &self.values[f as usize]
    }
    pub fn get_mut(&mut self, f: SearchField) -> &mut String {
        &mut self.values[f as usize]
    }
    pub fn reset(&mut self) {
        for v in &mut self.values { v.clear(); }
        self.local = true;
        self.tidal = true;
    }
}

#[derive(Default)]
pub struct SearchState {
    pub form: SearchForm,
    pub focus: SearchFocus,
    /// Show the advanced per-field filters (artist, album, title, …) under
    /// the query bar. Collapsed by default: just the query and the sources.
    pub show_filters: bool,
    pub results: Vec<crate::mopidy::models::SearchResult>,
    /// Hits ordered by source then kind (see `crate::search::group_hits`).
    pub flat: Vec<SearchHit>,
    /// What the results panel renders: section headers and hits.
    pub rows: Vec<crate::search::SearchRow>,
    /// Selection over `rows` (always a hit row).
    pub state: ListState,
    pub last_query: Option<String>,
    /// Track lists of albums shown in the detail panel, by album URI. An
    /// empty list means "looked up, nothing found" (so we don't retry).
    pub detail_cache: HashMap<String, Vec<Track>>,
    /// Selected track in the detail panel's list (when it has the focus).
    pub detail_state: ListState,
    /// Album URIs with a lookup in flight.
    pub detail_requested: std::collections::HashSet<String>,
    /// Finished lookups, handed from the background tasks to the UI thread.
    pub detail_slot: Arc<std::sync::Mutex<SearchDetailSlot>>,
}

#[derive(Default)]
pub struct SearchDetailSlot {
    pub done: Vec<(String, Vec<Track>)>,
}

impl SearchState {
    /// The highlighted result, if any.
    pub fn selected_hit(&self) -> Option<&SearchHit> {
        match self.rows.get(self.state.selected()?)? {
            crate::search::SearchRow::Hit(i) => self.flat.get(*i),
            _ => None,
        }
    }

    /// Move the selection to the next/previous hit (skipping headers).
    /// Returns `false` when already at that end.
    pub fn select_hit_delta(&mut self, delta: i32) -> bool {
        match crate::search::next_hit_row(&self.rows, self.state.selected(), delta) {
            Some(i) => {
                self.state.select(Some(i));
                // A different result has a different track list.
                self.detail_state = ListState::default();
                true
            }
            None => false,
        }
    }

    /// Track list shown in the detail panel for the highlighted result, once loaded.
    pub fn detail_tracks(&self) -> Option<&Vec<Track>> {
        self.detail_cache.get(&self.selected_hit()?.detail_key()?)
    }

    /// The track highlighted in the detail panel's list.
    pub fn selected_detail_track(&self) -> Option<&Track> {
        self.detail_tracks()?.get(self.detail_state.selected()?)
    }
}

#[derive(Debug, Clone)]
pub enum SearchHit {
    Track(Track),
    Album(crate::mopidy::models::Album),
    Artist(crate::mopidy::models::Artist),
}

#[derive(Default)]
pub struct PlaylistsState {
    pub items: Vec<LibRef>,
    pub state: ListState,
    pub current: Option<Playlist>,
    pub tracks_state: ListState,
    pub focus: PlaylistsFocus,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlaylistsFocus {
    #[default]
    List,
    Tracks,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AlbumsMode {
    #[default]
    Grid,
    Detail,
}

#[derive(Debug, Clone)]
pub struct AlbumCard {
    pub uri: String,
    pub name: String,
    pub artist: String,
    pub year: Option<String>,
    pub source: AlbumSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlbumSource { Local, Tidal, Other }

impl AlbumSource {
    pub fn from_uri(uri: &str) -> Self {
        if uri.starts_with("tidal:") { AlbumSource::Tidal }
        else if uri.starts_with("local:") || uri.starts_with("file:") || uri.starts_with("m3u:") {
            AlbumSource::Local
        } else { AlbumSource::Other }
    }
}

#[derive(Debug, Clone)]
pub struct AlbumDetail {
    pub card: AlbumCard,
    pub tracks: Vec<Track>,
    pub track_index: usize,
}

pub struct AlbumsState {
    pub mode: AlbumsMode,
    pub items: Vec<AlbumCard>,
    pub grid_index: usize,
    pub grid_offset_row: usize,
    /// Columns / visible rows of the grid as last rendered, so keyboard
    /// navigation moves by what is actually on screen.
    pub grid_cols: usize,
    pub grid_rows: usize,
    pub cover_protocols: HashMap<String, ratatui_image::protocol::StatefulProtocol>,
    pub cover_protocol_sizes: HashMap<String, (u16, u16)>,
    pub detail: Option<AlbumDetail>,
    pub loading: bool,
    pub loaded: bool,
    /// Tracks which album URIs we've already started a cover fetch for, so
    /// we don't re-spawn tasks on every render.
    pub cover_requested: std::collections::HashSet<String>,
}

impl Default for AlbumsState {
    fn default() -> Self {
        Self {
            mode: AlbumsMode::Grid,
            items: Vec::new(),
            grid_index: 0,
            grid_offset_row: 0,
            grid_cols: 0,
            grid_rows: 0,
            cover_protocols: HashMap::new(),
            cover_protocol_sizes: HashMap::new(),
            detail: None,
            loading: false,
            loaded: false,
            cover_requested: std::collections::HashSet::new(),
        }
    }
}

#[derive(Default)]
pub struct GoodiesState {
    pub available: bool,
    /// The server's goodies has Tidal's activity feed (`/tidal/feed`).
    pub feed: bool,
    pub recent: Vec<GoodiesItem>,
    pub most: Vec<GoodiesItem>,
    pub state: ListState,
    pub tab: GoodiesTab,
    /// 24 entries; counts per hour-of-day.
    pub heatmap_hours: Vec<u64>,
    /// 7 entries; counts per day-of-week (Mon..Sun).
    pub heatmap_dow: Vec<u64>,
    pub genres: Vec<(String, u64)>,
    pub totals: Option<serde_json::Value>,
    /// Tidal album IDs the user has favorited via goodies.
    pub favorites: std::collections::HashSet<String>,
    /// Tidal track / artist IDs in the user's favorites ("My Tracks", "My Artists").
    pub favorite_tracks: std::collections::HashSet<String>,
    pub favorite_artists: std::collections::HashSet<String>,
    /// Time window applied to every stats tab except Recent.
    pub period: GoodiesPeriod,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GoodiesPeriod {
    #[default]
    All,
    Week,
    Month,
    Year,
}

impl GoodiesPeriod {
    pub fn label(self) -> &'static str {
        match self {
            GoodiesPeriod::All => "All time",
            GoodiesPeriod::Week => "Week",
            GoodiesPeriod::Month => "Month",
            GoodiesPeriod::Year => "Year",
        }
    }
    pub fn next(self) -> Self {
        match self {
            GoodiesPeriod::All => GoodiesPeriod::Week,
            GoodiesPeriod::Week => GoodiesPeriod::Month,
            GoodiesPeriod::Month => GoodiesPeriod::Year,
            GoodiesPeriod::Year => GoodiesPeriod::All,
        }
    }
    /// Unix timestamp for the `since=` query argument; `None` means no filter.
    pub fn since(self) -> Option<i64> {
        let days: i64 = match self {
            GoodiesPeriod::All => return None,
            GoodiesPeriod::Week => 7,
            GoodiesPeriod::Month => 30,
            GoodiesPeriod::Year => 365,
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs() as i64;
        Some(now - days * 86_400)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GoodiesTab {
    #[default]
    Recent,
    MostPlayed,
    TopArtists,
    TopAlbums,
    Labels,
    Heatmap,
    Genres,
    Totals,
}

impl GoodiesTab {
    pub fn label(self) -> &'static str {
        match self {
            GoodiesTab::Recent => "Recent",
            GoodiesTab::MostPlayed => "Most Played",
            GoodiesTab::TopArtists => "Top Artists",
            GoodiesTab::TopAlbums => "Top Albums",
            GoodiesTab::Labels => "Labels",
            GoodiesTab::Heatmap => "When",
            GoodiesTab::Genres => "Genres",
            GoodiesTab::Totals => "Totals",
        }
    }
    pub fn next(self) -> Self {
        match self {
            GoodiesTab::Recent => GoodiesTab::MostPlayed,
            GoodiesTab::MostPlayed => GoodiesTab::TopArtists,
            GoodiesTab::TopArtists => GoodiesTab::TopAlbums,
            GoodiesTab::TopAlbums => GoodiesTab::Labels,
            GoodiesTab::Labels => GoodiesTab::Heatmap,
            GoodiesTab::Heatmap => GoodiesTab::Genres,
            GoodiesTab::Genres => GoodiesTab::Totals,
            GoodiesTab::Totals => GoodiesTab::Recent,
        }
    }
    pub fn prev(self) -> Self {
        match self {
            GoodiesTab::Recent => GoodiesTab::Totals,
            GoodiesTab::MostPlayed => GoodiesTab::Recent,
            GoodiesTab::TopArtists => GoodiesTab::MostPlayed,
            GoodiesTab::TopAlbums => GoodiesTab::TopArtists,
            GoodiesTab::Heatmap => GoodiesTab::Labels,
            GoodiesTab::Labels => GoodiesTab::TopAlbums,
            GoodiesTab::Genres => GoodiesTab::Heatmap,
            GoodiesTab::Totals => GoodiesTab::Genres,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GoodiesItem {
    pub uri: String,
    pub title: String,
    pub subtitle: String,
    pub count: Option<u32>,
}

/// Strip the Mopidy URI scheme to get the bare Tidal album ID (the form the
/// `tidal_goodies` HTTP endpoint expects). `tidal:album:12345` → `12345`.
pub fn tidal_album_id(uri: &str) -> Option<&str> {
    uri.strip_prefix("tidal:album:")
}

/// Bare Tidal track id: `tidal:track:<artist>:<album>:<track>` → `<track>`.
pub fn tidal_track_id(uri: &str) -> Option<&str> {
    uri.strip_prefix("tidal:track:")
        .and_then(|rest| rest.rsplit(':').next())
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

/// Bare Tidal artist id: `tidal:artist:<id>` → `<id>`.
pub fn tidal_artist_id(uri: &str) -> Option<&str> {
    uri.strip_prefix("tidal:artist:")
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

impl GoodiesState {
    /// Whether a Tidal album, track or artist URI is in the user's favorites.
    pub fn is_favorite(&self, uri: &str) -> bool {
        if let Some(id) = tidal_track_id(uri) {
            self.favorite_tracks.contains(id)
        } else if let Some(id) = tidal_artist_id(uri) {
            self.favorite_artists.contains(id)
        } else {
            tidal_album_id(uri).is_some_and(|id| self.favorites.contains(id))
        }
    }
}

#[derive(Default)]
pub struct StatusBar {
    pub message: String,
    pub kind: StatusKind,
    pub expires: Option<Instant>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StatusKind {
    #[default]
    Info,
    Ok,
    Warn,
    Err,
}

impl StatusBar {
    pub fn flash(&mut self, msg: impl Into<String>, kind: StatusKind) {
        self.message = msg.into();
        self.kind = kind;
        self.expires = Some(Instant::now() + Duration::from_secs(4));
    }
    pub fn maybe_clear(&mut self) {
        if let Some(t) = self.expires
            && Instant::now() >= t
        {
            self.message.clear();
            self.expires = None;
        }
    }
}

pub struct App {
    pub cfg: AppConfig,
    pub theme: Theme,
    pub client: Client,
    pub images: Arc<ImageCache>,

    pub view: View,
    pub prev_view: View,

    pub playback: PlaybackSnapshot,
    pub modes: Modes,
    pub queue: Vec<TlTrack>,
    pub audio: Option<AudioFormat>,
    pub bitrate: Option<u32>,
    /// Friendly ALSA card name behind mopidy's sink, fetched from the
    /// `tidal_goodies` plugin's `/audio/active` endpoint when available.
    pub dac_label: Option<String>,
    /// Chain verdict from `tidal_goodies`: e.g. "bit-perfect", "resampled".
    pub audio_verdict: Option<String>,
    /// Reason goodies gives for a non-bit-perfect verdict, if any.
    pub audio_verdict_reason: Option<String>,
    pub connected: bool,

    pub library: LibraryState,
    pub albums: AlbumsState,
    pub queue_state: QueueState,
    pub search: SearchState,
    pub playlists: PlaylistsState,
    pub goodies: GoodiesState,

    pub picker: Picker,
    pub cover_protocol: Option<StatefulProtocol>,
    pub cover_protocol_uri: Option<String>,
    pub cover_protocol_size: Option<(u16, u16)>,
    pub cover_uri_for_current: Option<String>,
    pub cover_fit_mode: CoverFitMode,
    /// The built-in visualizer source (see [`VisSource::Builtin`]).
    pub audio_reader: Option<Arc<AudioReader>>,
    /// mopivu's levels, once that source has been chosen.
    pub mopivu_reader: Option<Arc<AudioReader>>,
    pub vis_source: VisSource,
    pub visualizer: VisStyle,
    /// Where the needles of the analog VU meter are, between redraws.
    pub vu_needles: std::sync::Mutex<crate::ui::spectrum::Needles>,

    /// Cached cover URIs (raw image URI as returned by core.library.get_images)
    /// keyed by track or album URI.
    pub cover_url_by_uri: HashMap<String, String>,

    pub lyrics_cache: LyricsCache,
    pub lyrics: Option<Arc<ParsedLyrics>>,
    pub lyrics_key: Option<String>,
    pub show_lyrics: bool,

    pub metadata: Arc<MetadataState>,
    pub meta_slot: Arc<std::sync::Mutex<MetaSlot>>,
    /// Background task filling the queue with the rest of a radio; aborted
    /// when a new radio starts so its tracks don't land in the new queue.
    pub radio_fill: Option<tokio::task::JoinHandle<()>>,
    /// Tidal authorization link while the Mopidy server has no Tidal session.
    pub tidal_login: Option<String>,
    /// The login popup was dismissed with Esc (polling continues).
    pub tidal_login_hidden: bool,
    pub tidal_login_checked: Instant,
    /// Tidal/goodies credits of the album open in the Albums detail view,
    /// for every track (the view shows the selected track's).
    pub detail_credits: Option<serde_json::Value>,
    /// The login probe has run at least once since startup.
    pub tidal_login_probed_once: bool,
    /// Result of the background login probe, adopted on the next tick.
    pub tidal_probe: Arc<std::sync::Mutex<TidalProbe>>,
    pub meta_key: Option<String>,
    pub current_album_meta: Option<AlbumMeta>,
    pub current_artist_meta: Option<ArtistMeta>,
    pub current_artist_avatar_key: Option<String>,
    /// Per-image `StatefulProtocol` cache used by the Info view (album cover
    /// + artist avatar). Keyed by image cache key.
    pub info_protocols: HashMap<String, StatefulProtocol>,
    pub info_protocol_sizes: HashMap<String, (u16, u16)>,

    pub status: StatusBar,
    pub quit: bool,
    /// Monotonic ms-since-last-tick used to drive elapsed locally between
    /// MPD player-state updates.
    pub last_tick: Instant,
}

impl App {
    /// The reader of the visualizer source in use, if it has one.
    pub fn vis_reader(&self) -> Option<&Arc<AudioReader>> {
        match self.vis_source {
            VisSource::Builtin => self.audio_reader.as_ref(),
            VisSource::Mopivu => self.mopivu_reader.as_ref(),
        }
    }

    /// Where mopivu is: `mopivu` in the config, or the Mopidy host.
    pub fn mopivu_addr(&self) -> String {
        crate::audio::mopivu_addr(self.cfg.mopivu.as_deref().unwrap_or(&self.cfg.host))
    }

    /// Use `source` for the visualizer. mopivu's reader starts the first time
    /// it is chosen (needs the tokio runtime); a source that is not on screen
    /// stops listening by itself.
    pub fn set_vis_source(&mut self, source: VisSource) {
        if source == VisSource::Mopivu && self.mopivu_reader.is_none() {
            self.mopivu_reader = Some(crate::audio::spawn_mopivu_reader(self.mopivu_addr()));
        }
        self.vis_source = source;
    }

    pub fn new(
        cfg: AppConfig,
        client: Client,
        images: Arc<ImageCache>,
        picker: Picker,
        audio_reader: Option<Arc<AudioReader>>,
    ) -> Self {
        let theme = Theme::from_name(&cfg.theme);
        let visualizer = VisStyle::from_config(cfg.visualizer_style.as_deref());
        Self {
            cfg,
            theme,
            client,
            images,
            view: View::NowPlaying,
            prev_view: View::NowPlaying,
            playback: PlaybackSnapshot::default(),
            modes: Modes::default(),
            queue: Vec::new(),
            audio: None,
            bitrate: None,
            dac_label: None,
            audio_verdict: None,
            audio_verdict_reason: None,
            connected: false,
            library: LibraryState::default(),
            albums: AlbumsState::default(),
            queue_state: QueueState::default(),
            search: SearchState::default(),
            playlists: PlaylistsState::default(),
            goodies: GoodiesState::default(),
            picker,
            cover_protocol: None,
            cover_protocol_uri: None,
            cover_protocol_size: None,
            cover_uri_for_current: None,
            cover_fit_mode: CoverFitMode::Crop,
            audio_reader,
            mopivu_reader: None,
            vis_source: VisSource::Builtin,
            visualizer,
            vu_needles: Default::default(),
            cover_url_by_uri: HashMap::new(),
            lyrics_cache: LyricsCache::new(),
            lyrics: None,
            lyrics_key: None,
            show_lyrics: true,
            metadata: Arc::new(MetadataState::new()),
            meta_slot: Arc::new(std::sync::Mutex::new(MetaSlot::default())),
            radio_fill: None,
            tidal_login: None,
            tidal_login_hidden: false,
            tidal_login_checked: Instant::now(),
            detail_credits: None,
            tidal_login_probed_once: false,
            tidal_probe: Arc::new(std::sync::Mutex::new(TidalProbe::default())),
            meta_key: None,
            current_album_meta: None,
            current_artist_meta: None,
            current_artist_avatar_key: None,
            info_protocols: HashMap::new(),
            info_protocol_sizes: HashMap::new(),
            status: StatusBar::default(),
            quit: false,
            last_tick: Instant::now(),
        }
    }

    pub fn set_view(&mut self, v: View) {
        if self.view != v {
            self.prev_view = self.view;
            self.view = v;
            // Arriving at Search lands focus on the first form field so the
            // user can start typing immediately. Leaving Search drops focus
            // back to the form so global keys behave normally next time.
            if v == View::Search {
                if !matches!(self.search.focus, SearchFocus::Results) {
                    self.search.focus = SearchFocus::Field(0);
                }
            }
        }
    }

    /// Local elapsed extrapolation between playback snapshots so the progress
    /// bar keeps moving smoothly even when we only refresh playback state on
    /// MPD player events.
    pub fn tick_local_elapsed(&mut self) {
        let now = Instant::now();
        let delta = now.saturating_duration_since(self.last_tick);
        self.last_tick = now;
        if self.playback.state == PlayState::Playing {
            self.playback.elapsed_ms = self
                .playback
                .elapsed_ms
                .saturating_add(delta.as_millis() as i64);
        }
        self.status.maybe_clear();
        self.poll_lyrics_cache();
        self.poll_meta_slot();
        self.poll_search_detail();
    }

    /// Keep the Search detail panel fed: adopt finished album lookups, and
    /// (when the highlighted result changed) start the cover and track-list
    /// fetches for it. Called per tick, which also throttles fast scrolling.
    pub fn poll_search_detail(&mut self) {
        if self.view != View::Search { return; }
        let finished: Vec<_> = self.search.detail_slot.lock().unwrap().done.drain(..).collect();
        for (key, tracks) in finished {
            self.search.detail_requested.remove(&key);
            self.search.detail_cache.insert(key, tracks);
        }
        let Some(hit) = self.search.selected_hit() else { return };
        let (cover, detail) = (hit.cover_key(), hit.detail_key());
        if let Some(uri) = cover
            && !self.images.contains(&uri)
            && !self.albums.cover_requested.contains(&uri)
        {
            let card = AlbumCard {
                source: AlbumSource::from_uri(&uri),
                uri,
                name: String::new(),
                artist: String::new(),
                year: None,
            };
            crate::cmd::schedule_album_cover(self, &card);
        }
        if let Some(key) = detail
            && !self.search.detail_cache.contains_key(&key)
            && self.search.detail_requested.insert(key.clone())
        {
            let client = self.client.clone();
            let slot = self.search.detail_slot.clone();
            tokio::spawn(async move {
                let tracks = client
                    .lookup(vec![key.clone()])
                    .await
                    .ok()
                    .and_then(|mut m| m.remove(&key))
                    .unwrap_or_default();
                slot.lock().unwrap().done.push((key, tracks));
            });
        }
    }

    /// If a lyrics fetch was scheduled for the current track, check whether
    /// it landed in the cache and adopt it. Cheap mutex-lookup per tick.
    fn poll_lyrics_cache(&mut self) {
        let Some(key) = self.lyrics_key.clone() else { return; };
        if self.lyrics.is_some() { return; }
        if let Some(entry) = self.lyrics_cache.get(&key)
            && let Some(parsed) = entry
        {
            self.lyrics = Some(parsed);
        }
    }

    /// Per-tick check for background metadata results.
    pub fn poll_meta_slot(&mut self) {
        let Some(key) = self.meta_key.clone() else { return; };
        let mut slot = self.meta_slot.lock().unwrap();
        if slot.key.as_deref() != Some(key.as_str()) {
            return;
        }
        if self.current_album_meta.is_none()
            && let Some(a) = slot.album.take()
        {
            self.current_album_meta = Some(a);
        }
        if self.current_artist_meta.is_none()
            && let Some(a) = slot.artist.take()
        {
            self.current_artist_meta = Some(a);
        }
        if self.detail_credits.is_none()
            && let Some(c) = slot.album_credits.take()
        {
            self.detail_credits = Some(c);
        }
        if self.current_artist_avatar_key.is_none()
            && let Some(k) = slot.artist_avatar_key.take()
        {
            self.current_artist_avatar_key = Some(k);
        }
    }
}

#[derive(Default)]
pub struct TidalProbe {
    pub inflight: bool,
    /// `Some(url)` = login needed, `Some(None)` = logged in / no Tidal.
    pub result: Option<Option<String>>,
}

#[derive(Default)]
pub struct MetaSlot {
    pub key: Option<String>,
    pub album: Option<AlbumMeta>,
    pub artist: Option<ArtistMeta>,
    /// Cache key under which the decoded artist avatar (from fanart.tv) was
    /// stored in `App::images`. The Info view looks it up via this key.
    pub artist_avatar_key: Option<String>,
    /// Raw goodies album-credits payload for the Albums detail view.
    pub album_credits: Option<serde_json::Value>,
}

/// Inputs that mutate state asynchronously via the client. Returning a Cmd
/// instead of awaiting inline keeps the render loop responsive.
#[allow(dead_code)]
pub enum Cmd {
    Quit,
    None,
    RefreshAll,
    RefreshPlayback,
    RefreshQueue,
    RefreshModes,
    BrowseInto(Option<String>, String),
    BrowseUp,
    OpenAlbum(String),
    LoadPlaylists,
    OpenPlaylist(String),
    Play(Option<u32>),
    TogglePlayPause,
    Stop,
    Next,
    Prev,
    Seek(i64),
    SeekRelative(i64),
    Volume(i32),
    ToggleMute,
    ToggleRandom,
    ToggleRepeat,
    ToggleSingle,
    ToggleConsume,
    Add(Vec<String>),
    RemoveTlid(u32),
    MoveQueue { start: u32, end: u32, to: u32 },
    ClearQueue,
    ShuffleQueue,
    SaveQueueAs(String),
    DeletePlaylist(String),
    RefreshLibrary(Option<String>),
    Search,
    LoadGoodies,
    FetchCover(String),
    ToggleFavoriteAlbum(String),
    /// Add/remove a Tidal track or artist (or album) to/from the favorites.
    ToggleFavorite(String),
    /// Queue a Tidal radio seeded from a track or artist URI (goodies).
    StartRadio(String),
    /// Open the Tidal login link in the local browser.
    OpenTidalLogin,
    LoadAlbums,
    OpenAlbumDetail(String),
    BackToAlbumsGrid,
    PlayAlbum(String),
    QueueAlbum(String),
}

#[cfg(test)]
mod favorite_tests {
    use super::*;

    #[test]
    fn tidal_ids_come_from_the_right_part_of_each_uri() {
        assert_eq!(tidal_track_id("tidal:track:8992:534050382:534050397"), Some("534050397"));
        assert_eq!(tidal_artist_id("tidal:artist:8992"), Some("8992"));
        assert_eq!(tidal_album_id("tidal:album:534050382"), Some("534050382"));
        // Not Tidal, wrong kind, or mopidy-tidal's fake login item.
        assert_eq!(tidal_track_id("local:track:a/b.flac"), None);
        assert_eq!(tidal_track_id("tidal:track:login"), None);
        assert_eq!(tidal_artist_id("tidal:artist:login"), None);
        assert_eq!(tidal_artist_id("tidal:album:1"), None);
    }

    #[test]
    fn is_favorite_looks_in_the_set_for_the_uri_kind() {
        let mut g = GoodiesState::default();
        g.favorites.insert("1".into());
        g.favorite_tracks.insert("2".into());
        g.favorite_artists.insert("3".into());
        assert!(g.is_favorite("tidal:album:1"));
        assert!(g.is_favorite("tidal:track:9:9:2"));
        assert!(g.is_favorite("tidal:artist:3"));
        // The same id under another kind is not a favorite.
        assert!(!g.is_favorite("tidal:artist:1") && !g.is_favorite("tidal:album:3"));
        assert!(!g.is_favorite("local:track:x"));
    }
}
