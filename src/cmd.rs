//! Async executor: turns `Cmd`s into JSON-RPC calls and mutates `App` state.
//! Background-fetchable work (e.g. cover bytes) is spawned with `tokio::spawn`.

use anyhow::Result;
use ratatui::widgets::ListState;

use crate::app::{App, Cmd, SearchHit};
use crate::images::fetch_and_decode;
use crate::mopidy::models::{LibRef, PlayState, Track};

pub async fn apply(app: &mut App, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::None => {}
        Cmd::Quit => app.quit = true,
        Cmd::RefreshAll => refresh_all(app).await,
        Cmd::RefreshPlayback => refresh_playback(app).await,
        Cmd::RefreshQueue => refresh_queue(app).await,
        Cmd::RefreshModes => refresh_modes(app).await,
        Cmd::BrowseInto(uri, name) => browse_into(app, uri, name).await,
        Cmd::BrowseUp => browse_up(app).await,
        Cmd::OpenAlbum(uri) => open_album(app, uri).await,
        Cmd::LoadPlaylists => load_playlists(app).await,
        Cmd::OpenPlaylist(uri) => open_playlist(app, uri).await,
        Cmd::Play(tlid) => {
            log_err(app, "play", app.client.playback_play(tlid).await);
        }
        Cmd::TogglePlayPause => toggle_play_pause(app).await,
        Cmd::Stop => log_err(app, "stop", app.client.playback_stop().await),
        Cmd::Next => log_err(app, "next", app.client.playback_next().await),
        Cmd::Prev => log_err(app, "prev", app.client.playback_previous().await),
        Cmd::Seek(ms) => log_err(app, "seek", app.client.playback_seek(ms).await),
        Cmd::SeekRelative(delta) => {
            let target = (app.playback.elapsed_ms + delta).max(0);
            log_err(app, "seek", app.client.playback_seek(target).await);
        }
        Cmd::Volume(v) => log_err(app, "volume", app.client.set_volume(v.max(0) as u32).await),
        Cmd::ToggleMute => {
            match app.client.toggle_mute().await {
                Ok(muted) => app.status.flash(
                    if muted { "muted" } else { "unmuted" },
                    crate::app::StatusKind::Info,
                ),
                Err(e) => app.status.flash(e.0, crate::app::StatusKind::Err),
            }
        }
        Cmd::ToggleRandom => {
            let next = !app.modes.random;
            log_err(app, "random", app.client.set_random(next).await);
            app.modes.random = next;
        }
        Cmd::ToggleRepeat => {
            let next = !app.modes.repeat;
            log_err(app, "repeat", app.client.set_repeat(next).await);
            app.modes.repeat = next;
        }
        Cmd::ToggleSingle => {
            let next = !app.modes.single;
            log_err(app, "single", app.client.set_single(next).await);
            app.modes.single = next;
        }
        Cmd::ToggleConsume => {
            let next = !app.modes.consume;
            log_err(app, "consume", app.client.set_consume(next).await);
            app.modes.consume = next;
        }
        Cmd::Add(uris) => add_uris(app, uris).await,
        Cmd::RemoveTlid(tlid) => {
            log_err(
                app,
                "remove",
                app.client.tracklist_remove(vec![tlid]).await.map(|_| ()),
            );
            refresh_queue(app).await;
        }
        Cmd::MoveQueue { start, end, to } => {
            log_err(
                app,
                "move",
                app.client.tracklist_move(start, end, to).await,
            );
            refresh_queue(app).await;
        }
        Cmd::ClearQueue => {
            log_err(app, "clear", app.client.tracklist_clear().await);
            refresh_queue(app).await;
        }
        Cmd::ShuffleQueue => {
            log_err(app, "shuffle", app.client.tracklist_shuffle().await);
            refresh_queue(app).await;
        }
        Cmd::SaveQueueAs(name) => save_queue_as(app, name).await,
        Cmd::DeletePlaylist(uri) => {
            log_err(
                app,
                "delete playlist",
                app.client.playlist_delete(&uri).await.map(|_| ()),
            );
            load_playlists(app).await;
        }
        Cmd::RefreshLibrary(uri) => {
            log_err(
                app,
                "library refresh",
                app.client.library_refresh(uri.as_deref()).await,
            );
            app.status.flash("library refresh requested", crate::app::StatusKind::Ok);
        }
        Cmd::Search => search(app).await,
        Cmd::LoadGoodies => load_goodies(app).await,
        Cmd::FetchCover(uri) => fetch_cover_async(app, uri),
        Cmd::ToggleFavoriteAlbum(uri) => toggle_favorite_album(app, uri).await,
        Cmd::ToggleFavorite(uri) => toggle_favorite(app, uri).await,
        Cmd::StartRadio(uri) => start_radio(app, uri).await,
        Cmd::OpenTidalLogin => open_tidal_login(app),
        Cmd::LoadAlbums => load_albums(app).await,
        Cmd::OpenAlbumDetail(uri) => open_album_detail(app, uri).await,
        Cmd::BackToAlbumsGrid => {
            app.albums.mode = crate::app::AlbumsMode::Grid;
            app.albums.detail = None;
            // An album added to the library while in the detail view.
            if !app.albums.loaded {
                load_albums(app).await;
            }
        }
        Cmd::PlayAlbum(uri) => play_album(app, uri).await,
        Cmd::QueueAlbum(uri) => queue_album(app, uri).await,
    }
    Ok(())
}

fn log_err(app: &mut App, what: &str, r: crate::mopidy::client::Result<()>) {
    if let Err(e) = r {
        tracing::error!("{what}: {e}");
        app.status.flash(format!("{what}: {}", e.0), crate::app::StatusKind::Err);
    }
}

// ─── refresh helpers ────────────────────────────────────────────────────────

pub async fn refresh_all(app: &mut App) {
    // Ask about the Tidal login before anything that could touch Tidal: on a
    // server without a session, goodies (< 0.8.2) and mopidy-tidal can wedge
    // the whole of Mopidy for minutes if poked.
    probe_tidal_login_now(app).await;
    refresh_playback(app).await;
    refresh_queue(app).await;
    refresh_modes(app).await;
    if app.library.crumbs.is_empty() && app.library.entries.is_empty() {
        browse_into(app, None, "Library".into()).await;
    }
    check_goodies(app).await;
}

/// Bounded, inline login probe used at (re)connect so the answer is known
/// before other Tidal-touching calls. A timeout leaves the state unknown; the
/// background probe on the next tick tries again.
async fn probe_tidal_login_now(app: &mut App) {
    let probe = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.client.tidal_login_url(&app.cfg.host),
    )
    .await;
    if let Ok(url) = probe {
        app.tidal_login_checked = std::time::Instant::now();
        app.tidal_login_probed_once = true;
        if url.is_some() && app.tidal_login.is_none() {
            app.tidal_login_hidden = false;
        }
        app.tidal_login = url;
    }
}

/// Start a background probe asking Mopidy whether Tidal needs authorizing.
/// It never blocks the UI (without a session Mopidy can be slow to answer);
/// `apply_tidal_probe` adopts the result on a later tick. While login is
/// pending, `main` re-probes every few seconds — mopidy-tidal completes the
/// login server-side once the link is approved.
pub fn spawn_tidal_probe(app: &mut App) {
    {
        let mut p = app.tidal_probe.lock().unwrap();
        if p.inflight {
            return;
        }
        p.inflight = true;
    }
    app.tidal_login_checked = std::time::Instant::now();
    app.tidal_login_probed_once = true;
    let client = app.client.clone();
    let host = app.cfg.host.clone();
    let probe = app.tidal_probe.clone();
    tokio::spawn(async move {
        let url = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            client.tidal_login_url(&host),
        )
        .await;
        let mut p = probe.lock().unwrap();
        p.inflight = false;
        // A timeout says nothing about the login state: keep what we know.
        if let Ok(url) = url {
            p.result = Some(url);
        }
    });
}

/// Adopt a finished probe. When login flips to done, reload Tidal views.
pub async fn apply_tidal_probe(app: &mut App) {
    let Some(url) = app.tidal_probe.lock().unwrap().result.take() else { return };
    let was = app.tidal_login.is_some();
    if url.is_some() && !was {
        app.tidal_login_hidden = false;
    }
    let now = url.is_some();
    app.tidal_login = url;
    if was && !now {
        app.status.flash("Tidal connected", crate::app::StatusKind::Ok);
        app.albums.loaded = false;
        if app.view == crate::app::View::Albums {
            load_albums(app).await;
        }
        let tidal_crumb = app
            .library
            .crumbs
            .last()
            .and_then(|(u, _)| u.clone())
            .filter(|u| u.starts_with("tidal:"));
        if let Some(uri) = tidal_crumb {
            let (_, name) = app.library.crumbs.pop().unwrap_or((None, String::new()));
            browse_into(app, Some(uri), name).await;
        }
        load_favorites(app).await;
    }
}

/// Open the Tidal login link with the platform's opener (no-op over SSH
/// without a display; the URL is shown in the popup anyway).
fn open_tidal_login(app: &mut App) {
    let Some(url) = app.tidal_login.clone() else { return };
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let r = std::process::Command::new(opener)
        .arg(&url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if r.is_err() {
        app.status.flash("couldn't open a browser — open the link manually", crate::app::StatusKind::Warn);
    }
}

pub async fn refresh_playback(app: &mut App) {
    match app.client.fetch_playback().await {
        Ok(snap) => {
            let new_uri = snap.current.as_ref().map(|t| t.uri.clone());
            let changed = new_uri != app.playback.current.as_ref().map(|t| t.uri.clone());
            app.playback = snap;
            app.last_tick = std::time::Instant::now();
            if changed {
                app.cover_protocol = None;
                app.cover_protocol_uri = None;
                app.cover_uri_for_current = None;
                app.lyrics = None;
                app.lyrics_key = None;
                app.current_album_meta = None;
                app.current_artist_meta = None;
                app.current_artist_avatar_key = None;
                app.info_protocols.clear();
                app.info_protocol_sizes.clear();
                app.meta_key = None;
                if let Some(t) = app.playback.current.clone() {
                    schedule_cover_for_track(app, &t).await;
                    schedule_lyrics_for_track(app, &t);
                    schedule_metadata_for_track(app, &t);
                }
            }
            // Pull fresh chain info every player event, not just on URI change.
            // The GStreamer pipeline often hasn't negotiated caps yet on the
            // first poll after a track change → `active: false` and no format.
            // Subsequent play/seek events let us catch the real format once
            // mopidy has it. `refresh_audio_active` only overwrites `app.audio`
            // when the plugin returns a non-empty format, so paused/stopped
            // states don't blank the last-known chain.
            refresh_audio_active(app).await;
        }
        Err(e) => tracing::warn!("fetch_playback: {e}"),
    }
}

pub async fn refresh_queue(app: &mut App) {
    match app.client.get_tl_tracks().await {
        Ok(q) => {
            if app.queue_state.table.selected().is_none() && !q.is_empty() {
                app.queue_state.table.select(Some(0));
            }
            app.queue = q;
        }
        Err(e) => tracing::warn!("get_tl_tracks: {e}"),
    }
}

pub async fn refresh_modes(app: &mut App) {
    match app.client.get_modes().await {
        Ok(m) => app.modes = m,
        Err(e) => tracing::warn!("get_modes: {e}"),
    }
}

// ─── library ────────────────────────────────────────────────────────────────

/// Not a Mopidy URI: the entry mopytui adds to Tidal's directory for the
/// activity feed that goodies serves.
const FEED_URI: &str = "tidal:feed";
const TIDAL_ROOT_URI: &str = "tidal:directory";

/// The rows of the Feed directory from goodies' `/tidal/feed` answer: history
/// mixes and album releases, opened like any other mix or album. They come
/// newest first; the period ("This week", "Last month"…) heads each group.
fn feed_entries(feed: &serde_json::Value) -> Vec<LibRef> {
    const LABEL_W: usize = 12;
    let mut last_period = None;
    let mut out = Vec::new();
    for item in feed.get("activities").and_then(|a| a.as_array()).into_iter().flatten() {
        let text = |v: &serde_json::Value, key: &str| {
            v.get(key).and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
        };
        let (kind, uri, what) = if let Some(mix) = item.get("mix") {
            let title = text(mix, "title").unwrap_or_else(|| "History mix".into());
            let what = match text(mix, "subtitle") {
                Some(sub) => format!("{title} · {sub}"),
                None => title,
            };
            ("playlist", text(mix, "uri"), what)
        } else if let Some(album) = item.get("album") {
            let artists: Vec<String> = album
                .get("artists")
                .and_then(|a| a.as_array())
                .into_iter()
                .flatten()
                .filter_map(|a| text(a, "name"))
                .collect();
            let title = text(album, "title").unwrap_or_else(|| "New release".into());
            let what = if artists.is_empty() { title } else { format!("{} — {title}", artists.join(", ")) };
            ("album", text(album, "uri"), what)
        } else {
            continue;
        };
        let Some(uri) = uri else { continue };
        let period = match item.get("period").and_then(|p| p.as_str()) {
            Some("this_week") => "This week",
            Some("this_month") => "This month",
            Some("last_month") => "Last month",
            _ => "Older",
        };
        let label = if last_period.replace(period) == Some(period) { "" } else { period };
        out.push(LibRef { kind: kind.into(), uri, name: format!("{label:<LABEL_W$}{what}") });
    }
    out
}

/// What a library directory holds: Mopidy's own listing, plus the Feed entry
/// under Tidal when the server's goodies serves it, and the feed itself.
async fn library_entries(app: &App, uri: &Option<String>) -> crate::mopidy::client::Result<Vec<LibRef>> {
    if uri.as_deref() == Some(FEED_URI) {
        return Ok(feed_entries(&app.client.goodies_feed(50).await?));
    }
    let mut entries = app.client.browse(uri.clone()).await?;
    if uri.as_deref() == Some(TIDAL_ROOT_URI) && app.goodies.feed {
        entries.insert(0, LibRef { kind: "directory".into(), uri: FEED_URI.into(), name: "Feed".into() });
    }
    Ok(entries)
}

pub async fn browse_into(app: &mut App, uri: Option<String>, name: String) {
    app.library.loading = true;
    match library_entries(app, &uri).await {
        Ok(entries) => {
            app.library.crumbs.push((uri, name));
            app.library.entries = entries;
            app.library.entries_state = ListState::default();
            if !app.library.entries.is_empty() {
                app.library.entries_state.select(Some(0));
            }
            app.library.album_tracks = None;
            app.library.album_tracks_state = ListState::default();
            app.library.focus = crate::app::LibraryFocus::Entries;
        }
        Err(e) => app.status.flash(format!("browse: {}", e.0), crate::app::StatusKind::Err),
    }
    app.library.loading = false;
}

pub async fn browse_up(app: &mut App) {
    if app.library.crumbs.is_empty() { return; }
    app.library.crumbs.pop();
    let (uri, name) = app
        .library
        .crumbs
        .pop()
        .unwrap_or((None, "Library".to_string()));
    browse_into(app, uri, name).await;
}

/// Tidal URIs that hold a list of tracks but aren't albums: playlists and
/// mixes ("My Mix 1", "My Daily Discovery"…). `library.lookup` returns nothing
/// (mixes) or null placeholders (editorial playlists) for them; the playlists
/// provider and `library.browse` do resolve them.
fn is_tidal_tracklist(uri: &str) -> bool {
    uri.starts_with("tidal:playlist:") || uri.starts_with("tidal:mix:")
}

/// Tracks of a playlist or mix through the playlists provider.
async fn playlist_tracks(app: &App, uri: &str) -> crate::mopidy::client::Result<Vec<Track>> {
    let tracks = app.client.playlist_lookup(uri).await?.map(|p| p.tracks).unwrap_or_default();
    Ok(tracks.into_iter().filter(|t| !is_unresolved_placeholder(t)).collect())
}

/// Load the tracks of an album — or of a playlist / mix reached while
/// browsing — into the Library's track pane.
pub async fn open_album(app: &mut App, uri: String) {
    let looked_up = if is_tidal_tracklist(&uri) {
        playlist_tracks(app, &uri).await.map(|tracks| {
            let mut map = std::collections::HashMap::new();
            map.insert(uri.clone(), tracks);
            map
        })
    } else {
        app.client.lookup(vec![uri.clone()]).await
    };
    match looked_up {
        Ok(mut map) => {
            let tracks = map.remove(&uri).unwrap_or_default();
            if tracks.is_empty() {
                app.status.flash("no tracks found here", crate::app::StatusKind::Warn);
            }
            app.library.album_tracks_state = ListState::default();
            if !tracks.is_empty() {
                app.library.album_tracks_state.select(Some(0));
            }
            app.library.album_tracks = Some(tracks);
            app.library.focus = crate::app::LibraryFocus::Tracks;
        }
        Err(e) => app.status.flash(format!("lookup: {}", e.0), crate::app::StatusKind::Err),
    }
}

// ─── playlists ──────────────────────────────────────────────────────────────

pub async fn load_playlists(app: &mut App) {
    match app.client.playlists_as_list().await {
        Ok(items) => {
            if app.playlists.state.selected().is_none() && !items.is_empty() {
                app.playlists.state.select(Some(0));
            }
            app.playlists.items = items;
        }
        Err(e) => app.status.flash(format!("playlists: {}", e.0), crate::app::StatusKind::Err),
    }
}

pub async fn open_playlist(app: &mut App, uri: String) {
    match app.client.playlist_lookup(&uri).await {
        Ok(p) => {
            app.playlists.tracks_state = ListState::default();
            if let Some(p) = &p && !p.tracks.is_empty() {
                app.playlists.tracks_state.select(Some(0));
            }
            app.playlists.current = p;
            app.playlists.focus = crate::app::PlaylistsFocus::Tracks;
        }
        Err(e) => app.status.flash(format!("playlist: {}", e.0), crate::app::StatusKind::Err),
    }
}

async fn save_queue_as(app: &mut App, name: String) {
    let schemes = app.client.playlist_uri_schemes().await.unwrap_or_default();
    let scheme = schemes.iter().find(|s| s.as_str() == "m3u").cloned().or_else(|| schemes.first().cloned());
    match app.client.playlist_create(&name, scheme.as_deref()).await {
        Ok(Some(mut pl)) => {
            pl.tracks = app.queue.iter().map(|t| t.track.clone()).collect();
            if let Err(e) = app.client.playlist_save(&pl).await {
                app.status.flash(format!("save playlist: {}", e.0), crate::app::StatusKind::Err);
            } else {
                app.status.flash(format!("saved \"{name}\""), crate::app::StatusKind::Ok);
                load_playlists(app).await;
            }
        }
        Ok(None) => app.status.flash("playlist create returned null", crate::app::StatusKind::Warn),
        Err(e) => app.status.flash(format!("create: {}", e.0), crate::app::StatusKind::Err),
    }
}

// ─── playback ───────────────────────────────────────────────────────────────

pub async fn toggle_play_pause(app: &mut App) {
    let r = match app.playback.state {
        PlayState::Playing => app.client.playback_pause().await,
        PlayState::Paused => app.client.playback_resume().await,
        PlayState::Stopped => app.client.playback_play(None).await,
    };
    log_err(app, "play/pause", r);
}

pub async fn add_uris(app: &mut App, uris: Vec<String>) {
    let was_empty = app.queue.is_empty();
    let auto_play = was_empty && app.playback.state != PlayState::Playing;
    let uris = expand_tidal_playlists(app, uris).await;
    match app.client.tracklist_add(uris.clone(), None).await {
        Ok(added) => {
            let (good, dropped) = drop_unresolved(app, added).await;
            let msg = if dropped == 0 {
                format!("added {} track(s)", good.len())
            } else if good.is_empty() {
                format!("nothing playable ({dropped} skipped)")
            } else {
                format!("added {} ({dropped} skipped — unavailable)", good.len())
            };
            let kind = if good.is_empty() && dropped > 0 {
                crate::app::StatusKind::Err
            } else {
                crate::app::StatusKind::Ok
            };
            app.status.flash(msg, kind);
            refresh_queue(app).await;
            if auto_play
                && let Some(first) = good.first()
            {
                let _ = app.client.playback_play(Some(first.tlid)).await;
                refresh_playback(app).await;
            }
        }
        Err(e) => app.status.flash(format!("add: {}", e.0), crate::app::StatusKind::Err),
    }
}

/// `mopidy_tidal` expands some playlists/categories into placeholder refs
/// (`uri == "tidal:track:0:0:0"`, all-null metadata) that mopidy can't
/// actually play — it just 404-loops on each one. Strip them from the
/// tracklist before they pollute the queue.
async fn drop_unresolved(
    app: &mut App,
    added: Vec<crate::mopidy::models::TlTrack>,
) -> (Vec<crate::mopidy::models::TlTrack>, usize) {
    let (good, bad): (Vec<_>, Vec<_>) = added
        .into_iter()
        .partition(|tl| !is_unresolved_placeholder(&tl.track));
    if !bad.is_empty() {
        let tlids: Vec<u32> = bad.iter().map(|tl| tl.tlid).collect();
        let _ = app.client.tracklist_remove(tlids).await;
    }
    (good, bad.len())
}

fn is_unresolved_placeholder(t: &Track) -> bool {
    t.uri == "tidal:track:0:0:0"
}

/// `mopidy_tidal`'s `library.lookup(playlist_uri)` returns null placeholders
/// for editorial playlists (e.g. "Headphone Classics"), but `library.browse`
/// of the same URI returns the real track refs. Since `tracklist.add` goes
/// through lookup internally, expand any `tidal:playlist:*` URI via browse
/// before handing it off — the track URIs lookup fine individually.
async fn expand_tidal_playlists(app: &App, uris: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(uris.len());
    for uri in uris {
        if is_tidal_tracklist(&uri) {
            match app.client.browse(Some(uri.clone())).await {
                Ok(refs) => {
                    let tracks: Vec<String> = refs
                        .into_iter()
                        .filter(|r| r.kind == "track")
                        .map(|r| r.uri)
                        .collect();
                    if tracks.is_empty() {
                        out.push(uri);
                    } else {
                        out.extend(tracks);
                    }
                }
                Err(_) => out.push(uri),
            }
        } else {
            out.push(uri);
        }
    }
    out
}

// ─── search ─────────────────────────────────────────────────────────────────

pub async fn search(app: &mut App) {
    use crate::app::SearchField;
    use std::collections::HashMap;

    // Build per-field query map. Mopidy expects Vec<String> per key — we
    // pass a single phrase per filled field; users wanting multi-term AND
    // can just type a longer phrase since search is "contains" by default.
    let mut query: HashMap<String, Vec<String>> = HashMap::new();
    let mut label_parts: Vec<String> = Vec::new();
    for f in SearchField::ALL {
        let v = app.search.form.get(f).trim();
        if v.is_empty() { continue; }
        query.insert(f.mopidy_key().to_string(), vec![v.to_string()]);
        label_parts.push(format!("{}:{v}", f.label().to_lowercase()));
    }

    if query.is_empty() {
        app.status.flash("search: fill at least one field", crate::app::StatusKind::Warn);
        return;
    }

    let form = &app.search.form;
    let uris: Option<Vec<String>> = match (form.local, form.tidal) {
        (true, true) => None, // search everywhere
        (true, false) => Some(vec!["local:".into(), "file:".into(), "m3u:".into()]),
        (false, true) => Some(vec!["tidal:".into()]),
        (false, false) => {
            app.status.flash("search: enable Local or Tidal", crate::app::StatusKind::Warn);
            return;
        }
    };

    match app.client.search_query(query, uris, false).await {
        Ok(results) => {
            let mut flat: Vec<SearchHit> = Vec::new();
            for r in &results {
                // Mopidy-Local only fills `tracks` on search hits — derive
                // distinct albums from the tracks so the user sees both. We
                // dedupe by album URI to avoid one entry per matching track.
                if r.albums.is_empty() && !r.tracks.is_empty() {
                    let mut seen: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    for t in &r.tracks {
                        let Some(album) = &t.album else { continue };
                        let Some(uri) = album.uri.as_deref() else { continue };
                        if !seen.insert(uri.to_string()) { continue }
                        let mut a = album.clone();
                        // Tracks from local often have an album without
                        // artists; fall back to the track's artists so the
                        // result row isn't blank.
                        if a.artists.is_empty() { a.artists = t.artists.clone(); }
                        flat.push(SearchHit::Album(a));
                    }
                } else {
                    for a in &r.albums {
                        flat.push(SearchHit::Album(a.clone()));
                    }
                }
                for a in &r.artists {
                    flat.push(SearchHit::Artist(a.clone()));
                }
                for t in &r.tracks {
                    flat.push(SearchHit::Track(t.clone()));
                }
            }
            let (flat, rows) = crate::search::group_hits(flat);
            app.search.state = ListState::default();
            app.search.state.select(crate::search::first_hit_row(&rows));
            app.search.last_query = Some(label_parts.join(" · "));
            app.search.results = results;
            app.search.flat = flat;
            app.search.rows = rows;
            // Hand the keyboard to the results so Enter/j/k work right away.
            if !app.search.flat.is_empty() {
                app.search.focus = crate::app::SearchFocus::Results;
            }
        }
        Err(e) => app.status.flash(format!("search: {}", e.0), crate::app::StatusKind::Err),
    }
}

// ─── covers ─────────────────────────────────────────────────────────────────

/// Look up the cover image URI for the given track and schedule a background
/// fetch+decode into the shared image cache. Sets
/// `app.cover_uri_for_current` so the render loop materialises a protocol
/// on next frame.
pub async fn schedule_cover_for_track(app: &mut App, track: &Track) {
    // Try both the album URI and the track URI — some Mopidy backends only
    // expose cover images keyed by one or the other (Local, M3U, Tidal, etc).
    let mut candidates: Vec<String> = Vec::new();
    if let Some(album_uri) = track.album.as_ref().and_then(|a| a.uri.clone()) {
        candidates.push(album_uri);
    }
    candidates.push(track.uri.clone());
    candidates.sort();
    candidates.dedup();

    // Cache hit on any candidate?
    for c in &candidates {
        if let Some(image_uri) = app.cover_url_by_uri.get(c).cloned() {
            app.cover_uri_for_current = Some(image_uri.clone());
            if !app.images.contains(&image_uri) {
                fetch_cover_async(app, image_uri);
            }
            return;
        }
    }

    match app.client.get_images(candidates.clone()).await {
        Ok(map) => {
            // Pick the largest image across all candidates' results.
            let mut best: Option<(String, crate::mopidy::models::Image)> = None;
            for c in &candidates {
                if let Some(imgs) = map.get(c) {
                    for img in imgs {
                        let area = img.width.unwrap_or(0) as u64
                            * img.height.unwrap_or(0) as u64;
                        let current_area = best
                            .as_ref()
                            .map(|(_, b)| {
                                b.width.unwrap_or(0) as u64
                                    * b.height.unwrap_or(0) as u64
                            })
                            .unwrap_or(0);
                        if best.is_none() || area > current_area {
                            best = Some((c.clone(), img.clone()));
                        }
                    }
                }
            }
            if let Some((src, image)) = best {
                let image_uri = image.uri.clone();
                app.cover_url_by_uri.insert(src, image_uri.clone());
                app.cover_uri_for_current = Some(image_uri.clone());
                fetch_cover_async(app, image_uri);
            } else {
                tracing::info!(
                    "no cover returned by get_images for {:?}",
                    candidates
                );
            }
        }
        Err(e) => {
            tracing::warn!("get_images: {e}");
            app.status.flash(
                format!("cover lookup failed: {}", e.0),
                crate::app::StatusKind::Warn,
            );
        }
    }
}

/// Compute lyrics cache key, set it on the App, and spawn an HTTP fetch in
/// the background that writes the parsed result into the LyricsCache. The
/// per-tick `App::poll_lyrics_cache` adopts the result once it lands.
pub fn schedule_lyrics_for_track(app: &mut App, track: &Track) {
    let artist = track.artists_joined();
    let title = track.name.clone();
    let album = track.album_name().to_string();
    let dur_ms = track.length.unwrap_or(0) as i64;
    if artist.trim().is_empty() || title.trim().is_empty() {
        return;
    }
    let key = crate::lyrics::cache_key(&artist, &title, &album, dur_ms);
    app.lyrics_key = Some(key.clone());
    // Cached?
    if let Some(entry) = app.lyrics_cache.get(&key) {
        app.lyrics = entry;
        return;
    }
    let cache = app.lyrics_cache.clone();
    // Tidal's lyrics (through goodies) back lrclib up; local tracks are
    // matched to Tidal on the server. Not while Tidal needs a login.
    let tidal = (app.goodies.available
        && app.tidal_login.is_none()
        && (track.uri.starts_with("tidal:track:") || track.uri.starts_with("local:track:")))
    .then(|| crate::lyrics::TidalSource { client: app.client.clone(), uri: track.uri.clone() });
    tokio::spawn(async move {
        let _ = crate::lyrics::fetch_for(&cache, &artist, &title, &album, dur_ms, tidal).await;
    });
}

/// Spawn a MusicBrainz + Wikipedia lookup for the playing track's artist and
/// album. Results land in `app.meta_slot`; the per-tick poll adopts them.
pub fn schedule_metadata_for_track(app: &mut App, track: &Track) {
    let artist = track.artists_joined();
    let album = track.album_name().to_string();
    if artist.trim().is_empty() {
        return;
    }
    let key = format!("{}|{}", artist.to_lowercase(), album.to_lowercase());
    app.meta_key = Some(key.clone());
    // Reset the slot for this new key.
    {
        let mut slot = app.meta_slot.lock().unwrap();
        slot.key = Some(key.clone());
        slot.album = None;
        slot.artist = None;
        slot.artist_avatar_key = None;
    }
    let state = app.metadata.clone();
    let client = app.client.clone();
    let seed_track = track.clone();
    // goodies has no Tidal session to answer with while a login is pending.
    let tidal_ready = app.tidal_login.is_none();
    let slot = app.meta_slot.clone();
    let images = app.images.clone();
    let fanart_api_key = app.cfg.fanart_api_key.clone().unwrap_or_default();
    tokio::spawn(async move {
        let (album_res, artist_res, tidal_lookup) = tokio::join!(
            async {
                if album.trim().is_empty() {
                    None
                } else {
                    Some(state.album(&artist, &album).await)
                }
            },
            state.artist(&artist),
            async {
                if tidal_ready {
                    fetch_tidal_texts(&client, &seed_track).await
                } else {
                    TidalLookup::default()
                }
            },
        );
        let mut album_res = album_res;
        let mut artist_res = artist_res;
        if let Some(a) = album_res.as_mut() {
            a.tidal = tidal_lookup.review;
            a.track_credits = tidal_lookup.credits;
        }
        let tidal_image = tidal_lookup.bio.as_ref().and_then(|t| t.image.clone());
        artist_res.tidal = tidal_lookup.bio;

        // Capture the MBID before moving artist_res into the slot.
        let artist_mbid = artist_res
            .info
            .as_ref()
            .map(|i| i.id.clone())
            .filter(|s| !s.is_empty());

        {
            let mut s = slot.lock().unwrap();
            if s.key.as_deref() == Some(key.as_str()) {
                if let Some(a) = album_res { s.album = Some(a); }
                s.artist = Some(artist_res);
            }
        }

        // Artist thumbnail: fanart.tv when configured (needs an API key and
        // the MusicBrainz id), else the picture Tidal serves with the bio.
        let mut avatar: Option<(String, String)> = None;
        if let Some(mbid) = artist_mbid
            && !fanart_api_key.is_empty()
            && let Some(url) = state.fanart.artist_image_url(&mbid, &fanart_api_key).await
        {
            avatar = Some((format!("fanart:artist:{mbid}"), url));
        }
        if avatar.is_none()
            && let Some(url) = tidal_image
        {
            avatar = Some((format!("tidal:artist-image:{url}"), url));
        }
        let Some((cache_key, url)) = avatar else { return };
        // Reuse existing decode if cached from a previous run.
        if !images.contains(&cache_key) {
            match state.fanart.download_bytes(&url).await {
                Ok(bytes) => match image::load_from_memory(&bytes) {
                    Ok(img) => {
                        images.put(cache_key.clone(), std::sync::Arc::new(img));
                    }
                    Err(e) => tracing::warn!(
                        target: "mopytui::fanart",
                        "decode {cache_key}: {e}"
                    ),
                },
                Err(e) => tracing::warn!(
                    target: "mopytui::fanart",
                    "download {cache_key}: {e:#}"
                ),
            }
        }
        if images.contains(&cache_key) {
            let mut s = slot.lock().unwrap();
            if s.key.as_deref() == Some(key.as_str()) {
                s.artist_avatar_key = Some(cache_key);
            }
        }
    });
}

#[derive(Default)]
struct TidalLookup {
    review: Option<crate::mopidy::client::TidalText>,
    bio: Option<crate::mopidy::client::TidalText>,
    credits: Vec<crate::mopidy::client::TidalCredit>,
    /// Raw per-track credits of the whole album (goodies' payload), for views
    /// that pick the credits of whichever track is selected.
    album_credits: Option<serde_json::Value>,
}

/// Resolve the playing track's Tidal ids and fetch goodies' album review,
/// artist bio and the track's credits. Tidal URIs carry the ids directly;
/// `local:album:` goes through goodies' Tidal match (same album only) and
/// brings its own tag-based credits. Every failure just means "nothing".
async fn fetch_tidal_texts(
    client: &crate::mopidy::client::Client,
    track: &Track,
) -> TidalLookup {
    use crate::mopidy::client::track_credits;
    let album_uri = track.album.as_ref().and_then(|a| a.uri.as_deref());
    let artist_uri = track.artists.first().and_then(|a| a.uri.as_deref());
    let numeric = |s: &str| s.chars().all(|c| c.is_ascii_digit()) && !s.is_empty();
    let mut album_id = album_uri
        .and_then(|u| u.strip_prefix("tidal:album:"))
        .filter(|s| numeric(s))
        .map(String::from);
    let mut artist_id = artist_uri
        .and_then(|u| u.strip_prefix("tidal:artist:"))
        .filter(|s| numeric(s))
        .map(String::from);
    let mut credits = Vec::new();
    let mut tidal_credits_json = None;
    let mut album_credits = None;
    if album_id.is_none()
        && let Some(u) = album_uri.filter(|u| u.starts_with("local:album:"))
        && let Ok(Some(local)) = client.goodies_local_album(u).await
    {
        if let Some(cj) = &local.credits {
            credits = track_credits(cj, &track.uri, &track.name);
            album_credits = Some(cj.clone());
        }
        if let Some((a, ar)) = local.tidal {
            album_id = Some(a);
            artist_id = artist_id.or(ar);
        }
    } else if let Some(id) = &album_id {
        tidal_credits_json = client.goodies_album_credits(id).await.ok().flatten();
    }
    if let Some(cj) = tidal_credits_json {
        credits = track_credits(&cj, &track.uri, &track.name);
        album_credits = Some(cj);
    }
    let review = async {
        match &album_id {
            Some(id) => client.goodies_album_review(id).await.ok().flatten(),
            None => None,
        }
    };
    let bio = async {
        match &artist_id {
            Some(id) => client.goodies_artist_bio(id).await.ok().flatten(),
            None => None,
        }
    };
    let (review, bio) = tokio::join!(review, bio);
    TidalLookup { review, bio, credits, album_credits }
}

// ─── albums ─────────────────────────────────────────────────────────────────

/// Aggregate album entries from every backend that exposes them via
/// `core.library.browse`. We try a handful of known URIs in parallel — each
/// backend implements its own scheme, so misses are silent.
pub async fn load_albums(app: &mut App) {
    if app.albums.loading { return; }
    app.albums.loading = true;

    let probes: Vec<Option<String>> = vec![
        Some("local:directory?type=album".into()),
        // The only "My Albums" URI mopidy-tidal knows. Guessing other spellings
        // makes it log an ERROR with a traceback on the server every time.
        Some("tidal:my_albums".into()),
        // Generic: dump the root and recurse one level for any `album` refs.
        None,
    ];

    let mut all: Vec<crate::app::AlbumCard> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for probe in probes {
        let refs = match app.client.browse(probe.clone()).await {
            Ok(r) => r,
            Err(_) => continue,
        };
        for r in &refs {
            match r.kind.as_str() {
                "album" => {
                    if seen.insert(r.uri.clone()) {
                        all.push(crate::app::AlbumCard {
                            uri: r.uri.clone(),
                            name: r.name.clone(),
                            artist: String::new(),
                            year: None,
                            source: crate::app::AlbumSource::from_uri(&r.uri),
                        });
                    }
                }
                "directory" if probe.is_none() => {
                    // One level of recursion at the root.
                    if let Ok(sub) = app.client.browse(Some(r.uri.clone())).await {
                        for s in sub {
                            if s.kind == "album" && seen.insert(s.uri.clone()) {
                                all.push(crate::app::AlbumCard {
                                    uri: s.uri.clone(),
                                    name: s.name.clone(),
                                    artist: String::new(),
                                    year: None,
                                    source: crate::app::AlbumSource::from_uri(&s.uri),
                                });
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // Enrich the first ~80 with artist/year via a batched lookup of one
    // track each. That keeps the cards informative without blocking on
    // a huge multi-album RPC.
    let head_uris: Vec<String> = all.iter().take(80).map(|c| c.uri.clone()).collect();
    if !head_uris.is_empty()
        && let Ok(map) = app.client.lookup(head_uris.clone()).await
    {
        for card in all.iter_mut() {
            if let Some(tracks) = map.get(&card.uri)
                && let Some(first) = tracks.first()
            {
                card.artist = first.artists_joined();
                if card.year.is_none() {
                    card.year = first.date.clone().or_else(|| {
                        first.album.as_ref().and_then(|a| a.date.clone())
                    });
                }
            }
        }
    }

    all.sort_by(|a, b| {
        a.artist
            .to_lowercase()
            .cmp(&b.artist.to_lowercase())
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    app.albums.items = all;
    if app.albums.grid_index >= app.albums.items.len() {
        app.albums.grid_index = 0;
    }
    app.albums.loaded = true;
    app.albums.loading = false;

    app.status.flash(
        format!("loaded {} albums", app.albums.items.len()),
        crate::app::StatusKind::Ok,
    );
}

pub async fn open_album_detail(app: &mut App, uri: String) {
    let Some(card) = app.albums.items.iter().find(|c| c.uri == uri).cloned() else { return };
    let tracks: Vec<crate::mopidy::models::Track> = match app.client.lookup(vec![uri.clone()]).await {
        Ok(mut map) => map.remove(&uri).unwrap_or_default(),
        Err(_) => Vec::new(),
    };

    let mut detail = crate::app::AlbumDetail {
        card: card.clone(),
        tracks,
        track_index: 0,
    };

    // If we don't have a cover URI for this album yet, fetch + decode.
    if !app.cover_url_by_uri.contains_key(&uri)
        && let Ok(map) = app.client.get_images(vec![uri.clone()]).await
        && let Some(imgs) = map.get(&uri)
        && let Some(best) =
            imgs.iter().max_by_key(|i| (i.width.unwrap_or(0), i.height.unwrap_or(0)))
    {
        let image_uri = best.uri.clone();
        app.cover_url_by_uri.insert(uri.clone(), image_uri.clone());
        fetch_cover_async(app, image_uri);
    }

    // Enrich card if it was missing artist/year.
    if detail.card.artist.is_empty()
        && let Some(first) = detail.tracks.first()
    {
        detail.card.artist = first.artists_joined();
        if detail.card.year.is_none() {
            detail.card.year = first.date.clone();
        }
    }

    // Schedule MusicBrainz + Wikipedia in the background. We reuse the
    // existing meta_slot keyed by (artist|album) so the per-tick poll picks
    // up the result without a custom channel.
    let key = format!(
        "{}|{}",
        detail.card.artist.to_lowercase(),
        detail.card.name.to_lowercase()
    );
    app.meta_key = Some(key.clone());
    {
        let mut slot = app.meta_slot.lock().unwrap();
        slot.key = Some(key.clone());
        slot.album = None;
        slot.artist = None;
        slot.album_credits = None;
    }
    app.current_album_meta = None;
    app.current_artist_meta = None;
    app.detail_credits = None;
    let state = app.metadata.clone();
    let slot = app.meta_slot.clone();
    let artist = detail.card.artist.clone();
    let album = detail.card.name.clone();
    // Tidal's own review/bio via goodies, resolved from any track of the
    // album (they carry the album and artist URIs). Skipped while a Tidal
    // login is pending: goodies has no session to answer with.
    let seed_track = if app.tidal_login.is_none() { detail.tracks.first().cloned() } else { None };
    let client = app.client.clone();
    tokio::spawn(async move {
        let (a_meta, ar_meta, tidal) = tokio::join!(
            async {
                if album.trim().is_empty() { None } else { Some(state.album(&artist, &album).await) }
            },
            state.artist(&artist),
            async {
                match &seed_track {
                    Some(t) => fetch_tidal_texts(&client, t).await,
                    None => TidalLookup::default(),
                }
            },
        );
        let mut a_meta = a_meta;
        let mut ar_meta = ar_meta;
        if let Some(a) = a_meta.as_mut() { a.tidal = tidal.review; }
        ar_meta.tidal = tidal.bio;
        let mut s = slot.lock().unwrap();
        if s.key.as_deref() == Some(key.as_str()) {
            s.album_credits = tidal.album_credits;
            if let Some(a) = a_meta { s.album = Some(a); }
            s.artist = Some(ar_meta);
        }
    });

    app.albums.detail = Some(detail);
    app.albums.mode = crate::app::AlbumsMode::Detail;
}

pub async fn play_album(app: &mut App, uri: String) {
    if let Err(e) = app.client.tracklist_clear().await {
        app.status.flash(format!("clear: {}", e.0), crate::app::StatusKind::Err);
        return;
    }
    let uris = expand_tidal_playlists(app, vec![uri.clone()]).await;
    match app.client.tracklist_add(uris, None).await {
        Ok(added) => {
            let (good, dropped) = drop_unresolved(app, added).await;
            if let Some(first) = good.first() {
                let _ = app.client.playback_play(Some(first.tlid)).await;
            }
            refresh_queue(app).await;
            refresh_playback(app).await;
            let msg = if dropped == 0 {
                "playing album".to_string()
            } else if good.is_empty() {
                format!("album empty ({dropped} unavailable)")
            } else {
                format!("playing album ({dropped} skipped)")
            };
            let kind = if good.is_empty() && dropped > 0 {
                crate::app::StatusKind::Err
            } else {
                crate::app::StatusKind::Ok
            };
            app.status.flash(msg, kind);
        }
        Err(e) => app.status.flash(format!("add: {}", e.0), crate::app::StatusKind::Err),
    }
}

pub async fn queue_album(app: &mut App, uri: String) {
    let uris = expand_tidal_playlists(app, vec![uri]).await;
    match app.client.tracklist_add(uris, None).await {
        Ok(added) => {
            let (good, dropped) = drop_unresolved(app, added).await;
            let msg = if dropped == 0 {
                format!("queued {} tracks", good.len())
            } else if good.is_empty() {
                format!("nothing playable ({dropped} skipped)")
            } else {
                format!("queued {} ({dropped} skipped)", good.len())
            };
            let kind = if good.is_empty() && dropped > 0 {
                crate::app::StatusKind::Err
            } else {
                crate::app::StatusKind::Ok
            };
            app.status.flash(msg, kind);
            refresh_queue(app).await;
        }
        Err(e) => app.status.flash(format!("add: {}", e.0), crate::app::StatusKind::Err),
    }
}

/// Fire-and-forget background fetch of a cover for a specific album, dropping
/// the decoded image into the shared cache and tagging it as requested so
/// later renders don't re-spawn.
pub fn schedule_album_cover(app: &mut App, album: &crate::app::AlbumCard) {
    if app.albums.cover_requested.contains(&album.uri) { return; }
    app.albums.cover_requested.insert(album.uri.clone());
    let cache = app.images.clone();
    let client = app.client.clone();
    let album_uri = album.uri.clone();
    tokio::spawn(async move {
        // Resolve image URI once.
        let image_uri = match client.get_images(vec![album_uri.clone()]).await {
            Ok(map) => map
                .get(&album_uri)
                .and_then(|imgs| {
                    imgs.iter()
                        .max_by_key(|i| (i.width.unwrap_or(0), i.height.unwrap_or(0)))
                        .map(|i| i.uri.clone())
                }),
            Err(_) => None,
        };
        let Some(image_uri) = image_uri else { return };
        match fetch_and_decode(&client, &cache, &image_uri).await {
            // Also alias the decoded image under `album_uri` so the grid
            // renderer can find it without owning the album-uri → image-uri
            // map (which lives on the UI thread).
            Ok(arc) => cache.put(album_uri.clone(), arc),
            Err(e) => tracing::warn!("album cover {album_uri}: {e}"),
        }
    });
}

fn fetch_cover_async(app: &App, image_uri: String) {
    let cache = app.images.clone();
    let client = app.client.clone();
    tokio::spawn(async move {
        if let Err(e) = fetch_and_decode(&client, &cache, &image_uri).await {
            tracing::warn!("cover fetch {image_uri}: {e}");
        }
    });
}

// ─── goodies ────────────────────────────────────────────────────────────────

pub async fn check_goodies(app: &mut App) {
    match app.client.goodies_health().await {
        Ok(Some(health)) => {
            app.goodies.available = true;
            app.goodies.feed =
                health.pointer("/features/feed").and_then(|v| v.as_bool()) == Some(true);
            start_visualizer_feed(app, &health);
            // Pull favorites once so the ★ markers light up in library views.
            // Skipped while Tidal needs a login: goodies has no session to use.
            if app.tidal_login.is_none() {
                load_favorites(app).await;
            }
            // Initial audio snapshot — pulls DAC + live format + verdict.
            // Requires tidal_goodies >= 0.4.0; older plugins return 404 → no-op.
            refresh_audio_active(app).await;
        }
        _ => {
            app.goodies.available = false;
            app.goodies.feed = false;
        }
    }
}

/// Use goodies' WebSocket visualizer feed for the spectrum when the server
/// offers one and no explicit `audio_*` source is configured. Started once;
/// the reader only stays connected while the spectrum is on screen.
fn start_visualizer_feed(app: &mut App, health: &serde_json::Value) {
    if app.audio_reader.is_some() || app.cfg.audio_ws == Some(false) {
        return;
    }
    if health.pointer("/features/visualizer").and_then(|v| v.as_bool()) != Some(true) {
        return;
    }
    let url = format!(
        "ws://{}:{}/goodies/audio/visualizer",
        app.cfg.host, app.cfg.http_port
    );
    let reader = crate::audio::spawn_ws_reader(url);
    reader.set_delay_ms(app.cfg.visualizer_delay_ms.unwrap_or(0));
    app.audio_reader = Some(reader);
}

/// Pull the live chain snapshot from `tidal_goodies /audio/active`. Updates
/// `app.audio` (the live format), `app.dac_label`, and `app.audio_verdict`.
/// Mopidy's MPD frontend doesn't emit `audio:` in `status` against Mopidy
/// 4.0.0a2, so this endpoint is the only source of truth for rate/bits/channels.
pub async fn refresh_audio_active(app: &mut App) {
    if !app.goodies.available { return; }
    match app.client.goodies_audio_active().await {
        Ok(Some(a)) => {
            if a.dac_label.is_some() {
                app.dac_label = a.dac_label;
            }
            // `format` is None when no track is playing — keep last-known so
            // the UI doesn't flash empty between tracks.
            if a.format.is_some() {
                app.audio = a.format;
            }
            app.audio_verdict = a.verdict;
            app.audio_verdict_reason = a.verdict_reason;
        }
        Ok(None) => { /* older plugin without /audio/active */ }
        Err(e) => tracing::debug!("goodies audio_active: {e}"),
    }
}

pub async fn load_goodies(app: &mut App) {
    use crate::app::GoodiesTab;
    check_goodies(app).await;
    if !app.goodies.available { return; }
    let since = app.goodies.period.since();
    match app.goodies.tab {
        GoodiesTab::Recent => {
            let v = app.client.goodies_stats_recent(100).await.unwrap_or_default();
            app.goodies.recent = parse_goodies(&v);
        }
        GoodiesTab::MostPlayed => {
            let v = app.client.goodies_stats_most_played(100, since).await.unwrap_or_default();
            app.goodies.most = parse_goodies(&v);
        }
        GoodiesTab::TopArtists => {
            let v = app.client.goodies_stats_top_artists(100, since).await.unwrap_or_default();
            app.goodies.most = parse_goodies(&v);
        }
        GoodiesTab::TopAlbums => {
            let v = app.client.goodies_stats_top_albums(100, since).await.unwrap_or_default();
            app.goodies.most = parse_goodies(&v);
        }
        GoodiesTab::Labels => {
            let v = app.client.goodies_stats_top_labels(100, since).await.unwrap_or_default();
            app.goodies.most = parse_goodies(&v);
        }
        GoodiesTab::Heatmap => {
            let (h, d) = tokio::join!(
                app.client.goodies_stats_by_hour(since),
                app.client.goodies_stats_by_day_of_week(since),
            );
            app.goodies.heatmap_hours = parse_buckets(h.unwrap_or_default(), 24, "hour");
            app.goodies.heatmap_dow = parse_buckets(d.unwrap_or_default(), 7, "day_of_week");
        }
        GoodiesTab::Genres => {
            let v = app.client.goodies_stats_by_genre(50, since).await.unwrap_or_default();
            app.goodies.genres = parse_genres(&v);
        }
        GoodiesTab::Totals => {
            let (t, h) = tokio::join!(
                app.client.goodies_stats_totals(since),
                app.client.goodies_stats_by_hour(since),
            );
            app.goodies.totals = t.ok();
            app.goodies.heatmap_hours = parse_buckets(h.unwrap_or_default(), 24, "hour");
        }
    }
    if app.goodies.state.selected().is_none() {
        let has = match app.goodies.tab {
            GoodiesTab::Recent => !app.goodies.recent.is_empty(),
            GoodiesTab::MostPlayed | GoodiesTab::TopArtists | GoodiesTab::TopAlbums | GoodiesTab::Labels => {
                !app.goodies.most.is_empty()
            }
            _ => false,
        };
        if has { app.goodies.state.select(Some(0)); }
    }
}

/// Title without "(Remastered)", "[Live]" or " - Radio Edit" suffixes, for
/// comparing a local track with Tidal's copy of it.
fn clean_title(t: &str) -> String {
    let cut = t.find(['(', '[']).map(|i| &t[..i]).unwrap_or(t);
    let cut = cut.find(" - ").map(|i| &cut[..i]).unwrap_or(cut);
    let cut = cut.trim();
    if cut.is_empty() { t.trim().to_lowercase() } else { cut.to_lowercase() }
}

/// Replace the queue with a Tidal radio seeded from `uri` (track or artist)
/// via goodies and start playing. A local seed track plays first from the
/// user's own copy instead of Tidal's.
pub async fn start_radio(app: &mut App, uri: String) {
    if !app.goodies.available {
        app.status.flash("radio needs the goodies plugin", crate::app::StatusKind::Warn);
        return;
    }
    if app.tidal_login.is_some() {
        app.status.flash("Tidal needs a login first — press ! for the link", crate::app::StatusKind::Warn);
        return;
    }
    app.status.flash("building radio…", crate::app::StatusKind::Info);
    let radio = match app.client.goodies_radio(&uri, 100).await {
        Ok(Some(r)) if !r.tracks.is_empty() => r,
        Ok(_) => {
            app.status.flash("no radio available for this item", crate::app::StatusKind::Warn);
            return;
        }
        Err(e) => {
            app.status.flash(format!("radio: {}", e.0), crate::app::StatusKind::Err);
            return;
        }
    };
    let mut uris: Vec<String> = radio.tracks.iter().map(|(u, _)| u.clone()).collect();
    if uri.starts_with("local:track:") {
        // Tidal's radio starts with its own copy of the seed: swap in the local file.
        if let (Some((_, first)), Some(seed)) = (radio.tracks.first(), radio.seed_title.as_deref())
            && clean_title(first) == clean_title(seed)
        {
            uris.remove(0);
        }
        uris.insert(0, uri.clone());
    }

    // Adding ~100 Tidal tracks at once can block Mopidy for tens of seconds
    // (mopidy-tidal looks up each track's album) and freeze this UI with it.
    // Replace the queue with a first batch, start playing, and fill in the
    // rest in the background, a batch at a time.
    const BATCH: usize = 10;
    if let Some(h) = app.radio_fill.take() {
        h.abort();
    }
    log_err(app, "clear", app.client.tracklist_clear().await);
    let total = uris.len();
    let (first, rest) = uris.split_at(BATCH.min(total));
    match app.client.tracklist_add(first.to_vec(), None).await {
        Ok(added) => {
            let (good, _) = drop_unresolved(app, added).await;
            if let Some(t) = good.first() {
                log_err(app, "play", app.client.playback_play(Some(t.tlid)).await);
            }
        }
        Err(e) => {
            app.status.flash(format!("radio: {}", e.0), crate::app::StatusKind::Err);
            return;
        }
    }
    if !rest.is_empty() {
        let client = app.client.clone();
        let rest: Vec<String> = rest.to_vec();
        app.radio_fill = Some(tokio::spawn(async move {
            for chunk in rest.chunks(BATCH) {
                if let Err(e) = client.tracklist_add(chunk.to_vec(), None).await {
                    tracing::warn!("radio fill: {}", e.0);
                    break;
                }
            }
        }));
    }
    refresh_queue(app).await;
    refresh_playback(app).await;
    app.status.flash(
        format!("radio: {total} tracks (filling in the background)"),
        crate::app::StatusKind::Ok,
    );
}

pub async fn load_favorites(app: &mut App) {
    let (albums, tracks, artists) = tokio::join!(
        app.client.goodies_favorite_ids("albums"),
        app.client.goodies_favorite_ids("tracks"),
        app.client.goodies_favorite_ids("artists"),
    );
    if let Ok(Some(ids)) = albums {
        app.goodies.favorites = ids.into_iter().collect();
    }
    if let Ok(Some(ids)) = tracks {
        app.goodies.favorite_tracks = ids.into_iter().collect();
    }
    if let Ok(Some(ids)) = artists {
        app.goodies.favorite_artists = ids.into_iter().collect();
    }
}

/// Add/remove a Tidal track or artist to/from the user's favorites ("My
/// Tracks" / "My Artists" under Library › Tidal). Albums go through
/// [`toggle_favorite_album`], which also keeps the Albums grid in sync.
pub async fn toggle_favorite(app: &mut App, uri: String) {
    let (kind, what, id) = if let Some(id) = crate::app::tidal_track_id(&uri) {
        ("tracks", "track", id.to_string())
    } else if let Some(id) = crate::app::tidal_artist_id(&uri) {
        ("artists", "artist", id.to_string())
    } else if crate::app::tidal_album_id(&uri).is_some() {
        return toggle_favorite_album(app, uri).await;
    } else {
        app.status.flash("favorites are for Tidal tracks, artists and albums", crate::app::StatusKind::Warn);
        return;
    };
    let next = !app.goodies.is_favorite(&uri);
    match app.client.goodies_set_favorite(kind, &id, next).await {
        Ok(true) => {
            let set = if kind == "tracks" { &mut app.goodies.favorite_tracks } else { &mut app.goodies.favorite_artists };
            if next {
                set.insert(id);
                app.status.flash(format!("★ {what} added to your Tidal favorites"), crate::app::StatusKind::Ok);
            } else {
                set.remove(&id);
                app.status.flash(format!("{what} removed from your Tidal favorites"), crate::app::StatusKind::Info);
            }
        }
        Ok(false) => app.status.flash(
            "goodies plugin not installed on the server",
            crate::app::StatusKind::Warn,
        ),
        Err(e) => app.status.flash(format!("favorite: {}", e.0), crate::app::StatusKind::Err),
    }
}

pub async fn toggle_favorite_album(app: &mut App, uri: String) {
    let Some(id) = crate::app::tidal_album_id(&uri) else {
        app.status.flash("not a Tidal album", crate::app::StatusKind::Warn);
        return;
    };
    let id = id.to_string();
    let currently = app.goodies.favorites.contains(&id);
    let next = !currently;
    match app.client.goodies_set_favorite("albums", &id, next).await {
        Ok(true) => {
            if next {
                app.goodies.favorites.insert(id);
                app.status.flash("★ added to your Tidal library", crate::app::StatusKind::Ok);
                // The Albums grid is built from "My Albums": reload it the
                // next time it is shown so the new album appears.
                app.albums.loaded = false;
            } else {
                app.goodies.favorites.remove(&id);
                app.status.flash("removed from your Tidal library", crate::app::StatusKind::Info);
                // Drop it from the grid right away (no reload needed).
                if let Some(i) = app.albums.items.iter().position(|c| c.uri == uri) {
                    app.albums.items.remove(i);
                    app.albums.grid_index = app.albums.grid_index.min(app.albums.items.len().saturating_sub(1));
                }
            }
        }
        Ok(false) => app.status.flash(
            "goodies plugin not installed on the server",
            crate::app::StatusKind::Warn,
        ),
        Err(e) => app.status.flash(format!("favorite: {}", e.0), crate::app::StatusKind::Err),
    }
}

/// Common field names goodies uses for "how many plays" across endpoints.
const COUNT_KEYS: &[&str] = &[
    "count",
    "plays",
    "play_count",
    "playcount",
    "n_plays",
    "play_counts",
    "n",
    "total",
    "value",
    "occurrences",
];

fn pick_count(v: &serde_json::Value) -> Option<u64> {
    for k in COUNT_KEYS {
        if let Some(n) = v.get(*k).and_then(|x| x.as_u64()) {
            return Some(n);
        }
    }
    None
}

fn parse_buckets(v: serde_json::Value, n: usize, key_field: &str) -> Vec<u64> {
    // Accept either:
    //  • a plain numeric array [c0, c1, ...]
    //  • a map of "key: count"
    //  • an array of {<key>: i, count: c}
    let mut out = vec![0u64; n];
    if let Some(arr) = v.as_array() {
        if arr.iter().all(|x| x.is_number()) {
            for (i, x) in arr.iter().enumerate().take(n) {
                out[i] = x.as_u64().unwrap_or(0);
            }
            return out;
        }
        for item in arr {
            let idx = item.get(key_field).and_then(|x| x.as_u64()).map(|n| n as usize);
            let count = pick_count(item).unwrap_or(0);
            if let Some(i) = idx
                && i < n
            {
                out[i] = count;
            }
        }
    } else if let Some(obj) = v.as_object() {
        for (k, val) in obj {
            if let Some(c) = val.as_u64() {
                if let Ok(i) = k.parse::<usize>()
                    && i < n
                {
                    out[i] = c;
                }
            } else if let Some(c) = pick_count(val) {
                if let Ok(i) = k.parse::<usize>()
                    && i < n
                {
                    out[i] = c;
                }
            }
        }
    }
    tracing::debug!(target: "mopytui::goodies", "parse_buckets({key_field}): {:?}", out);
    out
}

fn parse_genres(v: &serde_json::Value) -> Vec<(String, u64)> {
    let arr = v.as_array().cloned().unwrap_or_default();
    let mut out: Vec<(String, u64)> = arr
        .into_iter()
        .filter_map(|x| {
            let g = x.get("genre")
                .or_else(|| x.get("name"))
                .and_then(|v| v.as_str())?
                .to_string();
            let c = pick_count(&x).unwrap_or(0);
            Some((g, c))
        })
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1));
    if !out.is_empty() {
        tracing::debug!(target: "mopytui::goodies", "parse_genres: {} entries, top={:?}", out.len(), out.first());
    }
    out
}

fn parse_goodies(v: &serde_json::Value) -> Vec<crate::app::GoodiesItem> {
    let arr = v.as_array().cloned().unwrap_or_default();
    if let Some(sample) = arr.first() {
        tracing::debug!(target: "mopytui::goodies", "parse_goodies sample: {}", sample);
    }
    arr.into_iter()
        .map(|x| {
            // Track which field gave us the title so we can avoid using it
            // again for the subtitle (otherwise endpoints that key by artist
            // end up showing "Artist · Artist").
            let (title, title_src) = ["title", "name", "track", "track_name", "album", "artist", "label"]
                .iter()
                .find_map(|k| {
                    x.get(*k)
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| (s.to_string(), *k))
                })
                .unwrap_or_default();
            let subtitle = ["artist", "album_artist", "album", "year"]
                .iter()
                .filter(|k| **k != title_src)
                .find_map(|k| {
                    x.get(*k)
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                })
                .unwrap_or_default();
            let uri = x.get("uri").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let count = pick_count(&x).map(|n| n as u32);
            crate::app::GoodiesItem { uri, title, subtitle, count }
        })
        .collect()
}


#[cfg(test)]
mod tidal_tracklist_tests {
    use super::*;

    #[test]
    fn feed_rows_open_like_mixes_and_albums_and_are_grouped_by_period() {
        let feed = serde_json::json!({"unseen": 1, "activities": [
            {"type": "album_release", "period": "this_week",
             "album": {"uri": "tidal:album:77", "title": "Luck and Strange", "artists": [{"name": "David Gilmour"}]}},
            {"type": "history_mix", "period": "this_week",
             "mix": {"uri": "tidal:mix:008a", "title": "November 2026", "subtitle": "Led Zeppelin and more"}},
            {"type": "history_mix", "period": "last_month",
             "mix": {"uri": "tidal:mix:0083", "title": "October 2026", "subtitle": ""}},
            {"type": "history_mix", "period": "whenever", "mix": {"uri": "tidal:mix:0001", "title": "Old"}},
            {"type": "something_else", "period": "older"},
            {"type": "history_mix", "period": "older", "mix": {"title": "no uri"}},
        ]});
        let rows = feed_entries(&feed);
        let got: Vec<(&str, &str, &str)> = rows.iter().map(|r| (r.kind.as_str(), r.uri.as_str(), r.name.as_str())).collect();
        assert_eq!(got, vec![
            ("album", "tidal:album:77", "This week   David Gilmour — Luck and Strange"),
            ("playlist", "tidal:mix:008a", "            November 2026 · Led Zeppelin and more"),
            ("playlist", "tidal:mix:0083", "Last month  October 2026"),
            ("playlist", "tidal:mix:0001", "Older       Old"),
        ]);
        assert!(rows.iter().all(|r| r.kind == "album" || is_tidal_tracklist(&r.uri)));
        assert!(feed_entries(&serde_json::json!({})).is_empty());
    }

    /// Manual check against a server whose goodies has the feed (≥ 0.15):
    /// `MOPYTUI_HOST=192.168.1.10 cargo test live_feed -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_feed_shows_up_under_tidal_and_its_rows_open() {
        let host = std::env::var("MOPYTUI_HOST").expect("set MOPYTUI_HOST");
        let mut app = App::new(
            crate::config::AppConfig::default(),
            crate::mopidy::Client::new(&host, 6680),
            std::sync::Arc::new(crate::images::ImageCache::new()),
            ratatui_image::picker::Picker::halfblocks(),
            None,
        );
        check_goodies(&mut app).await;
        assert!(app.goodies.feed, "goodies on {host} has no feed");
        browse_into(&mut app, Some(TIDAL_ROOT_URI.into()), "Tidal".into()).await;
        assert_eq!(app.library.entries[0].uri, FEED_URI);
        browse_into(&mut app, Some(FEED_URI.into()), "Feed".into()).await;
        for e in &app.library.entries { println!("{:8} {} {}", e.kind, e.uri, e.name); }
        let first = app.library.entries.first().expect("an empty feed").clone();
        open_album(&mut app, first.uri.clone()).await;
        let tracks = app.library.album_tracks.as_ref().expect("tracks");
        println!("{} tracks, first: {}", tracks.len(), tracks[0].name);
        assert!(!tracks.is_empty());
    }

    #[test]
    fn playlists_and_mixes_are_tracklists_albums_are_not() {
        assert!(is_tidal_tracklist("tidal:mix:0022ed081bc0f608165ce3ac9a891d"));
        assert!(is_tidal_tracklist("tidal:playlist:36ea71a8-445e-41a4-82ab-6628c581535d"));
        assert!(!is_tidal_tracklist("tidal:album:123"));
        assert!(!is_tidal_tracklist("tidal:mixes"));
        assert!(!is_tidal_tracklist("local:album:md5:x"));
    }

    /// Manual check against a real server with mopidy-tidal logged in:
    /// `MOPYTUI_HOST=192.168.1.10 cargo test live_mix -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_mix_opens_in_the_library_and_expands_for_the_queue() {
        let host = std::env::var("MOPYTUI_HOST").expect("set MOPYTUI_HOST");
        let client = crate::mopidy::Client::new(&host, 6680);
        let mut app = App::new(
            crate::config::AppConfig::default(),
            client,
            std::sync::Arc::new(crate::images::ImageCache::new()),
            ratatui_image::picker::Picker::halfblocks(),
            None,
        );
        let mixes = app.client.browse(Some("tidal:mixes".into())).await.expect("browse mixes");
        let mix = mixes.iter().find(|r| r.uri.starts_with("tidal:mix:")).expect("a mix");
        println!("mix: {} ({})", mix.name, mix.kind);
        assert_eq!(mix.kind, "playlist");

        open_album(&mut app, mix.uri.clone()).await;
        let tracks = app.library.album_tracks.clone().unwrap_or_default();
        println!("tracks in pane: {} — first: {:?}", tracks.len(), tracks.first().map(|t| (&t.name, t.artists_joined())));
        assert!(!tracks.is_empty(), "mix must list its tracks");
        assert_eq!(app.library.focus, crate::app::LibraryFocus::Tracks);

        let uris = expand_tidal_playlists(&app, vec![mix.uri.clone()]).await;
        println!("expanded for the queue: {} track uris", uris.len());
        assert!(uris.len() > 1 && uris.iter().all(|u| u.starts_with("tidal:track:")));
    }
}
