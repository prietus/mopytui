use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::models::{
    AudioFormat, Image, LibRef, Modes, PlayState, PlaybackSnapshot, Playlist, Ref, SearchResult,
    TlTrack, Track,
};

/// Combined snapshot of mopidy's audio sink as reported by `tidal_goodies >=
/// 0.4.0` (`GET /audio/active`). Contains the DAC label, the live GStreamer
/// caps, and a synthesized verdict about whether the chain is bit-perfect.
#[derive(Debug, Clone, Default)]
pub struct AudioActive {
    pub dac_label: Option<String>,
    pub format: Option<AudioFormat>,
    pub verdict: Option<String>,
    /// Why the verdict isn't "bit-perfect" when goodies says so
    /// (e.g. `dsd-decoded-to-pcm`).
    pub verdict_reason: Option<String>,
}

/// Editorial text from Tidal (album review / artist biography) as served by
/// goodies. `image` is only set for artist bios.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TidalText {
    pub text: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
}

/// Extract `<url>` from mopidy-tidal's "Please visit <url> to log in." item.
pub fn tidal_login_url_in(name: &str) -> Option<String> {
    let rest = &name[name.find("Please visit ")? + "Please visit ".len()..];
    let url = &rest[..rest.find(" to log in")?];
    (!url.is_empty() && !url.contains(char::is_whitespace)).then(|| url.to_string())
}

/// Drop mopidy-tidal's fake login hits (URI ends in `:login`) from search.
fn without_login_hits(mut results: Vec<SearchResult>) -> Vec<SearchResult> {
    let fake = |uri: &Option<String>, name: &str| {
        uri.as_deref().is_some_and(|u| u.starts_with("tidal:") && u.ends_with(":login"))
            || tidal_login_url_in(name).is_some()
    };
    for r in &mut results {
        r.tracks.retain(|t| !fake(&Some(t.uri.clone()), &t.name));
        r.albums.retain(|a| !fake(&a.uri, &a.name));
        r.artists.retain(|a| !fake(&a.uri, &a.name));
    }
    results
}

/// A Tidal radio: `(uri, title)` of each track and the seed's title.
#[derive(Debug, Clone, Default)]
pub struct Radio {
    pub tracks: Vec<(String, String)>,
    pub seed_title: Option<String>,
}

/// One credit line for a track: a role and who held it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TidalCredit {
    pub role: String,
    pub names: Vec<String>,
}

/// What goodies knows about a `local:album:`: its Tidal match (only when it
/// is the same album, not a compilation sharing recordings) and the credits
/// payload (tags first, Tidal as fallback) in the shape of `/albums/<id>/credits`.
#[derive(Debug, Clone, Default)]
pub struct LocalAlbum {
    pub tidal: Option<(String, Option<String>)>,
    pub credits: Option<Value>,
}

/// Pick the credits of one track out of an album credits payload
/// (`{"tracks": [{"id", "title", "track_num", "credits": [...]}]}`). Matches
/// by track id (Tidal URIs end in it, local ones are the full URI), then by
/// title.
pub fn track_credits(v: &Value, track_uri: &str, title: &str) -> Vec<TidalCredit> {
    let Some(tracks) = v.get("tracks").and_then(|t| t.as_array()) else { return Vec::new() };
    let last = track_uri.rsplit(':').next().unwrap_or("");
    let id_of = |t: &Value| t.get("id").and_then(|x| x.as_str().map(String::from).or_else(|| x.as_u64().map(|n| n.to_string())));
    let found = tracks
        .iter()
        .find(|t| id_of(t).is_some_and(|id| id == track_uri || (!last.is_empty() && id == last)))
        .or_else(|| {
            let want = title.trim().to_lowercase();
            if want.is_empty() { return None; }
            tracks.iter().find(|t| {
                t.get("title").and_then(|x| x.as_str()).is_some_and(|s| s.trim().to_lowercase() == want)
            })
        });
    let Some(t) = found else { return Vec::new() };
    t.get("credits")
        .and_then(|c| c.as_array())
        .map(|groups| {
            groups
                .iter()
                .filter_map(|g| {
                    let role = g.get("role")?.as_str()?.to_string();
                    let names: Vec<String> = g
                        .get("contributors")?
                        .as_array()?
                        .iter()
                        .filter_map(|c| c.get("name").and_then(|n| n.as_str()).map(String::from))
                        .collect();
                    (!names.is_empty()).then_some(TidalCredit { role, names })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone)]
pub struct Client {
    inner: reqwest::Client,
    base: Arc<String>,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct ClientError(pub String);

impl From<reqwest::Error> for ClientError {
    fn from(e: reqwest::Error) -> Self { Self(format!("http: {e}")) }
}
impl From<serde_json::Error> for ClientError {
    fn from(e: serde_json::Error) -> Self { Self(format!("json: {e}")) }
}

pub type Result<T> = std::result::Result<T, ClientError>;

#[derive(Serialize)]
struct RpcReq<'a> {
    jsonrpc: &'a str,
    id: u32,
    method: &'a str,
    params: Value,
}

#[derive(Deserialize)]
struct RpcResp {
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct GoodiesFavorite {
    id: String,
}

#[allow(dead_code)]
impl Client {
    pub fn new(host: &str, port: u16) -> Self {
        let inner = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("reqwest client build");
        Self { inner, base: Arc::new(format!("http://{host}:{port}")) }
    }

    pub fn base_url(&self) -> &str { &self.base }
    pub fn rpc_url(&self) -> String { format!("{}/mopidy/rpc", self.base) }

    fn goodies_url(&self, suffix: &str) -> String {
        // The plugin was renamed `mopidy-tidal-goodies` → `mopidy-goodies`
        // in v0.6.0 and its HTTP routes moved from `/tidal_goodies/*` to
        // `/goodies/*` at the same time.
        format!("{}/goodies{suffix}", self.base)
    }

    pub fn image_url(&self, uri: &str) -> String {
        if uri.starts_with("http://") || uri.starts_with("https://") {
            uri.to_string()
        } else if uri.starts_with('/') {
            format!("{}{uri}", self.base)
        } else {
            format!("{}/{uri}", self.base)
        }
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let body = RpcReq { jsonrpc: "2.0", id: 1, method, params };
        let resp = self
            .inner
            .post(self.rpc_url())
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json::<RpcResp>()
            .await?;
        if let Some(err) = resp.error {
            return Err(ClientError(format!("rpc {method}: {err}")));
        }
        Ok(resp.result.unwrap_or(Value::Null))
    }

    // ─── library ────────────────────────────────────────────────────────────

    pub async fn search(&self, query: &str, uris: Option<Vec<String>>) -> Result<Vec<SearchResult>> {
        let v = self
            .call(
                "core.library.search",
                json!({ "query": { "any": [query] }, "uris": uris }),
            )
            .await?;
        Ok(without_login_hits(serde_json::from_value(v)?))
    }

    pub async fn search_query(
        &self,
        query: HashMap<String, Vec<String>>,
        uris: Option<Vec<String>>,
        exact: bool,
    ) -> Result<Vec<SearchResult>> {
        let v = self
            .call(
                "core.library.search",
                json!({ "query": query, "uris": uris, "exact": exact }),
            )
            .await?;
        Ok(without_login_hits(serde_json::from_value(v)?))
    }

    async fn browse_raw(&self, uri: Option<String>) -> Result<Vec<LibRef>> {
        let v = self.call("core.library.browse", json!({ "uri": uri })).await?;
        let raw: Vec<Ref> = serde_json::from_value(v)?;
        Ok(raw.into_iter().map(Ref::into_lib).collect())
    }

    /// Browse without mopidy-tidal's fake "Please visit … to log in" entries.
    pub async fn browse(&self, uri: Option<String>) -> Result<Vec<LibRef>> {
        let mut refs = self.browse_raw(uri).await?;
        refs.retain(|r| tidal_login_url_in(&r.name).is_none());
        Ok(refs)
    }

    /// URL to authorize the Mopidy server with Tidal, or `None` when it is
    /// already logged in (or mopidy-tidal isn't installed). Without a session
    /// mopidy-tidal answers every Tidal call with one fake item named
    /// "Please visit <url> to log in." — in PKCE mode that URL points to
    /// "localhost", which is rewritten to the Mopidy host.
    pub async fn tidal_login_url(&self, host: &str) -> Option<String> {
        let refs = self.browse_raw(Some("tidal:directory".into())).await.ok()?;
        let url = refs.iter().find_map(|r| tidal_login_url_in(&r.name))?;
        Some(url.replace("://localhost", &format!("://{host}")).replace("://127.0.0.1", &format!("://{host}")))
    }

    pub async fn lookup(&self, uris: Vec<String>) -> Result<HashMap<String, Vec<Track>>> {
        let v = self.call("core.library.lookup", json!({ "uris": uris })).await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn get_images(&self, uris: Vec<String>) -> Result<HashMap<String, Vec<Image>>> {
        let v = self
            .call("core.library.get_images", json!({ "uris": uris }))
            .await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn get_distinct(&self, field: &str) -> Result<Vec<String>> {
        let v = self
            .call(
                "core.library.get_distinct",
                json!({ "field": field, "query": {} }),
            )
            .await?;
        Ok(serde_json::from_value(v).unwrap_or_default())
    }

    pub async fn library_refresh(&self, uri: Option<&str>) -> Result<()> {
        let params = match uri {
            Some(u) => json!({ "uri": u }),
            None => json!({}),
        };
        self.call("core.library.refresh", params).await?;
        Ok(())
    }

    // ─── tracklist ──────────────────────────────────────────────────────────

    pub async fn get_tl_tracks(&self) -> Result<Vec<TlTrack>> {
        let v = self.call("core.tracklist.get_tl_tracks", json!({})).await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn tracklist_add(
        &self,
        uris: Vec<String>,
        at_position: Option<u32>,
    ) -> Result<Vec<TlTrack>> {
        let v = self
            .call(
                "core.tracklist.add",
                json!({ "uris": uris, "at_position": at_position }),
            )
            .await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn tracklist_clear(&self) -> Result<()> {
        self.call("core.tracklist.clear", json!({})).await?;
        Ok(())
    }

    pub async fn tracklist_index(&self, tlid: u32) -> Result<Option<u32>> {
        let v = self.call("core.tracklist.index", json!({ "tlid": tlid })).await?;
        Ok(serde_json::from_value(v).unwrap_or(None))
    }

    pub async fn tracklist_remove(&self, tlids: Vec<u32>) -> Result<Vec<TlTrack>> {
        let v = self
            .call(
                "core.tracklist.remove",
                json!({ "criteria": { "tlid": tlids } }),
            )
            .await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn tracklist_move(&self, start: u32, end: u32, to_position: u32) -> Result<()> {
        self.call(
            "core.tracklist.move",
            json!({ "start": start, "end": end, "to_position": to_position }),
        )
        .await?;
        Ok(())
    }

    pub async fn tracklist_shuffle(&self) -> Result<()> {
        self.call("core.tracklist.shuffle", json!({})).await?;
        Ok(())
    }

    // ─── playback ───────────────────────────────────────────────────────────

    pub async fn playback_play(&self, tlid: Option<u32>) -> Result<()> {
        let params = if let Some(id) = tlid { json!({ "tlid": id }) } else { json!({}) };
        self.call("core.playback.play", params).await?;
        Ok(())
    }
    pub async fn playback_pause(&self) -> Result<()> {
        self.call("core.playback.pause", json!({})).await?;
        Ok(())
    }
    pub async fn playback_resume(&self) -> Result<()> {
        self.call("core.playback.resume", json!({})).await?;
        Ok(())
    }
    pub async fn playback_stop(&self) -> Result<()> {
        self.call("core.playback.stop", json!({})).await?;
        Ok(())
    }
    pub async fn playback_next(&self) -> Result<()> {
        self.call("core.playback.next", json!({})).await?;
        Ok(())
    }
    pub async fn playback_previous(&self) -> Result<()> {
        self.call("core.playback.previous", json!({})).await?;
        Ok(())
    }
    pub async fn playback_seek(&self, time_position_ms: i64) -> Result<()> {
        self.call("core.playback.seek", json!({ "time_position": time_position_ms }))
            .await?;
        Ok(())
    }

    // ─── mixer ──────────────────────────────────────────────────────────────

    pub async fn set_volume(&self, volume: u32) -> Result<()> {
        self.call("core.mixer.set_volume", json!({ "volume": volume.min(100) }))
            .await?;
        Ok(())
    }
    pub async fn toggle_mute(&self) -> Result<bool> {
        let curr = self.call("core.mixer.get_mute", json!({})).await?;
        let curr: Option<bool> = serde_json::from_value(curr).unwrap_or(None);
        let next = !curr.unwrap_or(false);
        self.call("core.mixer.set_mute", json!({ "mute": next })).await?;
        Ok(next)
    }

    // ─── modes (random / repeat / single / consume) ─────────────────────────

    pub async fn get_modes(&self) -> Result<Modes> {
        let (r, rep, s, c) = tokio::join!(
            self.call("core.tracklist.get_random", json!({})),
            self.call("core.tracklist.get_repeat", json!({})),
            self.call("core.tracklist.get_single", json!({})),
            self.call("core.tracklist.get_consume", json!({})),
        );
        Ok(Modes {
            random: r.ok().and_then(|v| serde_json::from_value(v).ok()).unwrap_or(false),
            repeat: rep.ok().and_then(|v| serde_json::from_value(v).ok()).unwrap_or(false),
            single: s.ok().and_then(|v| serde_json::from_value(v).ok()).unwrap_or(false),
            consume: c.ok().and_then(|v| serde_json::from_value(v).ok()).unwrap_or(false),
        })
    }
    pub async fn set_random(&self, on: bool) -> Result<()> {
        self.call("core.tracklist.set_random", json!({ "value": on })).await?;
        Ok(())
    }
    pub async fn set_repeat(&self, on: bool) -> Result<()> {
        self.call("core.tracklist.set_repeat", json!({ "value": on })).await?;
        Ok(())
    }
    pub async fn set_single(&self, on: bool) -> Result<()> {
        self.call("core.tracklist.set_single", json!({ "value": on })).await?;
        Ok(())
    }
    pub async fn set_consume(&self, on: bool) -> Result<()> {
        self.call("core.tracklist.set_consume", json!({ "value": on })).await?;
        Ok(())
    }

    // ─── playlists ──────────────────────────────────────────────────────────

    pub async fn playlists_as_list(&self) -> Result<Vec<LibRef>> {
        let v = self.call("core.playlists.as_list", json!({})).await?;
        let raw: Vec<Ref> = serde_json::from_value(v)?;
        Ok(raw.into_iter().map(Ref::into_lib).collect())
    }

    pub async fn playlist_lookup(&self, uri: &str) -> Result<Option<Playlist>> {
        let v = self.call("core.playlists.lookup", json!({ "uri": uri })).await?;
        if v.is_null() { return Ok(None); }
        Ok(serde_json::from_value(v)?)
    }

    pub async fn playlist_save(&self, playlist: &Playlist) -> Result<Option<Playlist>> {
        let v = self
            .call("core.playlists.save", json!({ "playlist": playlist }))
            .await?;
        if v.is_null() { return Ok(None); }
        Ok(serde_json::from_value(v)?)
    }

    pub async fn playlist_create(&self, name: &str, scheme: Option<&str>) -> Result<Option<Playlist>> {
        let params = match scheme {
            Some(s) => json!({ "name": name, "uri_scheme": s }),
            None => json!({ "name": name }),
        };
        let v = self.call("core.playlists.create", params).await?;
        if v.is_null() { return Ok(None); }
        Ok(serde_json::from_value(v)?)
    }

    pub async fn playlist_delete(&self, uri: &str) -> Result<bool> {
        let v = self.call("core.playlists.delete", json!({ "uri": uri })).await?;
        Ok(serde_json::from_value(v).unwrap_or(false))
    }

    pub async fn playlist_uri_schemes(&self) -> Result<Vec<String>> {
        let v = self.call("core.playlists.get_uri_schemes", json!({})).await?;
        Ok(serde_json::from_value(v).unwrap_or_default())
    }

    // ─── aggregated state ───────────────────────────────────────────────────

    pub async fn fetch_playback(&self) -> Result<PlaybackSnapshot> {
        let (state, tl_track, pos, vol) = tokio::join!(
            self.call("core.playback.get_state", json!({})),
            self.call("core.playback.get_current_tl_track", json!({})),
            self.call("core.playback.get_time_position", json!({})),
            self.call("core.mixer.get_volume", json!({})),
        );
        let state_str: String = state
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_else(|| "stopped".to_string());
        let (current, current_tlid) = match tl_track {
            Ok(v) if !v.is_null() => {
                let tlid = v.get("tlid").and_then(|x| x.as_u64()).map(|x| x as u32);
                let track: Option<Track> =
                    v.get("track").cloned().and_then(|t| serde_json::from_value(t).ok());
                (track, tlid)
            }
            _ => (None, None),
        };
        let elapsed_ms = pos.ok().and_then(|v| serde_json::from_value::<i64>(v).ok()).unwrap_or(0);
        let volume = vol
            .ok()
            .and_then(|v| serde_json::from_value::<Option<i32>>(v).ok())
            .flatten()
            .unwrap_or(-1);
        Ok(PlaybackSnapshot {
            state: PlayState::from_str(&state_str),
            current,
            current_tlid,
            elapsed_ms,
            volume,
        })
    }

    pub async fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>> {
        Ok(self
            .inner
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?
            .to_vec())
    }

    // ─── tidal-goodies (optional plugin) ────────────────────────────────────

    pub async fn goodies_health(&self) -> Result<Option<Value>> {
        let resp = self.inner.get(self.goodies_url("/_health")).send().await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(resp.error_for_status()?.json().await?))
    }

    /// Ids of the user's Tidal favorites of one kind (`albums`, `tracks`,
    /// `artists`). `Ok(None)` when goodies isn't installed.
    pub async fn goodies_favorite_ids(&self, kind: &str) -> Result<Option<Vec<String>>> {
        let resp = self
            .inner
            .get(self.goodies_url(&format!("/favorites/{kind}")))
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let items: Vec<GoodiesFavorite> = resp.error_for_status()?.json().await?;
        Ok(Some(items.into_iter().map(|i| i.id).collect()))
    }

    /// Add or remove a Tidal favorite. `Ok(false)` when goodies isn't installed.
    pub async fn goodies_set_favorite(&self, kind: &str, id: &str, favorited: bool) -> Result<bool> {
        let resp = if favorited {
            self.inner
                .post(self.goodies_url(&format!("/favorites/{kind}")))
                .json(&json!({ "id": id }))
                .send()
                .await?
        } else {
            self.inner
                .delete(self.goodies_url(&format!("/favorites/{kind}/{id}")))
                .send()
                .await?
        };
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }
        resp.error_for_status()?;
        Ok(true)
    }

    /// Tidal's activity feed (goodies ≥ 0.15): releases by followed artists
    /// and the monthly history mixes, newest first.
    pub async fn goodies_feed(&self, limit: u32) -> Result<Value> {
        let url = format!("{}?limit={limit}", self.goodies_url("/tidal/feed"));
        Ok(self.inner.get(url).send().await?.error_for_status()?.json().await?)
    }

    pub async fn goodies_stats_recent(&self, limit: u32) -> Result<Value> {
        let url = format!("{}?limit={limit}", self.goodies_url("/stats/recent"));
        Ok(self.inner.get(url).send().await?.error_for_status()?.json().await?)
    }

    pub async fn goodies_stats_most_played(&self, limit: u32, since: Option<i64>) -> Result<Value> {
        let mut url = format!("{}?limit={limit}", self.goodies_url("/stats/most-played"));
        if let Some(s) = since { url.push_str(&format!("&since={s}")); }
        Ok(self.inner.get(url).send().await?.error_for_status()?.json().await?)
    }

    pub async fn goodies_stats_top_artists(&self, limit: u32, since: Option<i64>) -> Result<Value> {
        let mut url = format!("{}?limit={limit}", self.goodies_url("/stats/top-artists"));
        if let Some(s) = since { url.push_str(&format!("&since={s}")); }
        Ok(self.inner.get(url).send().await?.error_for_status()?.json().await?)
    }

    pub async fn goodies_stats_top_albums(&self, limit: u32, since: Option<i64>) -> Result<Value> {
        let mut url = format!("{}?limit={limit}", self.goodies_url("/stats/top-albums"));
        if let Some(s) = since { url.push_str(&format!("&since={s}")); }
        Ok(self.inner.get(url).send().await?.error_for_status()?.json().await?)
    }

    pub async fn goodies_stats_by_genre(&self, limit: u32, since: Option<i64>) -> Result<Value> {
        let mut url = format!("{}?limit={limit}", self.goodies_url("/stats/by-genre"));
        if let Some(s) = since { url.push_str(&format!("&since={s}")); }
        Ok(self.inner.get(url).send().await?.error_for_status()?.json().await?)
    }

    /// GET a goodies text endpoint. Any non-success status (no review, Tidal
    /// not logged in, plugin missing) is treated as "nothing to show".
    async fn goodies_text(&self, path: &str) -> Result<Option<TidalText>> {
        let resp = self.inner.get(self.goodies_url(path)).send().await?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let v: Value = resp.json().await?;
        let text = v.get("text").and_then(|t| t.as_str()).map(str::trim).unwrap_or("");
        if text.is_empty() {
            return Ok(None);
        }
        let get = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
        Ok(Some(TidalText { text: text.to_string(), source: get("source"), image: get("image") }))
    }

    /// Tidal's lyrics for a track URI (Tidal or local) via goodies. `Ok(None)`
    /// when Tidal has none or the server's goodies predates the endpoint.
    pub async fn goodies_lyrics(&self, uri: &str) -> Result<Option<crate::lyrics::ParsedLyrics>> {
        let resp = self
            .inner
            .get(self.goodies_url("/tidal/lyrics"))
            .query(&[("uri", uri)])
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let v: Value = resp.json().await?;
        let s = |k: &str| v.get(k).and_then(|x| x.as_str());
        let lyrics = crate::lyrics::from_tidal(s("text"), s("subtitles"), s("provider"));
        Ok(lyrics.has_text().then_some(lyrics))
    }

    pub async fn goodies_album_review(&self, id: &str) -> Result<Option<TidalText>> {
        self.goodies_text(&format!("/tidal/albums/{id}/review")).await
    }

    pub async fn goodies_artist_bio(&self, id: &str) -> Result<Option<TidalText>> {
        self.goodies_text(&format!("/tidal/artists/{id}/bio")).await
    }

    /// Per-track credits for a Tidal album, raw (see [`track_credits`]).
    pub async fn goodies_album_credits(&self, id: &str) -> Result<Option<Value>> {
        let resp = self.inner.get(self.goodies_url(&format!("/tidal/albums/{id}/credits"))).send().await?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        Ok(Some(resp.json().await?))
    }

    /// goodies' view of a `local:album:` (Tidal match + credits). `None` when
    /// the endpoint isn't available for it.
    pub async fn goodies_local_album(&self, uri: &str) -> Result<Option<LocalAlbum>> {
        let resp = self
            .inner
            .get(self.goodies_url("/local/album"))
            .query(&[("uri", uri)])
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let v: Value = resp.json().await?;
        let tidal = v
            .get("tidal")
            .filter(|t| t.get("same_album").and_then(|b| b.as_bool()) == Some(true))
            .and_then(|t| {
                let id = |k: &str| t.get(k).and_then(|x| x.as_str().map(String::from).or_else(|| x.as_u64().map(|n| n.to_string())));
                id("album_id").map(|a| (a, id("artist_id")))
            });
        let credits = v.get("credits").filter(|c| !c.is_null()).cloned();
        Ok(Some(LocalAlbum { tidal, credits }))
    }

    pub async fn goodies_stats_top_labels(&self, limit: u32, since: Option<i64>) -> Result<Value> {
        let mut url = format!("{}?limit={limit}", self.goodies_url("/stats/top-labels"));
        if let Some(s) = since { url.push_str(&format!("&since={s}")); }
        Ok(self.inner.get(url).send().await?.error_for_status()?.json().await?)
    }

    /// Tidal radio seeded from any track/artist URI. `Ok(None)` when goodies
    /// has no radio for the seed (404).
    pub async fn goodies_radio(&self, uri: &str, limit: u32) -> Result<Option<Radio>> {
        let resp = self
            .inner
            .get(self.goodies_url("/tidal/radio"))
            .query(&[("uri", uri), ("limit", &limit.to_string())])
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let v: Value = resp.error_for_status()?.json().await?;
        let s = |x: &Value, k: &str| x.get(k).and_then(|u| u.as_str()).map(String::from);
        let tracks = v
            .get("tracks")
            .and_then(|t| t.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|t| Some((s(t, "uri")?, s(t, "title").unwrap_or_default())))
                    .collect()
            })
            .unwrap_or_default();
        let seed_title = v.get("seed").and_then(|x| s(x, "title"));
        Ok(Some(Radio { tracks, seed_title }))
    }

    pub async fn goodies_stats_by_day_of_week(&self, since: Option<i64>) -> Result<Value> {
        let mut url = self.goodies_url("/stats/by-day-of-week");
        if let Some(s) = since { url.push_str(&format!("?since={s}")); }
        Ok(self.inner.get(url).send().await?.error_for_status()?.json().await?)
    }

    pub async fn goodies_stats_by_hour(&self, since: Option<i64>) -> Result<Value> {
        let mut url = self.goodies_url("/stats/by-hour");
        if let Some(s) = since { url.push_str(&format!("?since={s}")); }
        Ok(self.inner.get(url).send().await?.error_for_status()?.json().await?)
    }

    pub async fn goodies_stats_totals(&self, since: Option<i64>) -> Result<Value> {
        let mut url = self.goodies_url("/stats/totals");
        if let Some(s) = since { url.push_str(&format!("?since={s}")); }
        Ok(self.inner.get(url).send().await?.error_for_status()?.json().await?)
    }

    /// Live snapshot of mopidy's audio sink. Requires `tidal_goodies >= 0.4.0`
    /// (`/audio/active`). Mopidy's MPD frontend does not expose `audio:` in
    /// `status` against Mopidy 4.0.0a2, so this is the only path to a real
    /// sample-rate / bit-depth / DAC for the current track.
    pub async fn goodies_audio_active(&self) -> Result<Option<AudioActive>> {
        let resp = self.inner.get(self.goodies_url("/audio/active")).send().await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let v: Value = resp.error_for_status()?.json().await?;
        let dac_label = ["/output/card/name", "/output/card/id", "/output/device"]
            .iter()
            .find_map(|p| {
                v.pointer(p)
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            });
        let active = v.get("active").and_then(|x| x.as_bool()).unwrap_or(false);
        let format = if active {
            v.pointer("/format").and_then(|f| {
                let rate = f.get("rate")?.as_u64()? as u32;
                let bits = f.get("bits")?.as_u64()? as u32;
                let channels = f.get("channels")?.as_u64()? as u32;
                if rate == 0 { return None; }
                Some(AudioFormat { rate, bits, channels })
            })
        } else {
            None
        };
        let verdict = v
            .pointer("/chain/verdict")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let verdict_reason = v
            .pointer("/chain/reason")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        Ok(Some(AudioActive { dac_label, format, verdict, verdict_reason }))
    }
}

#[cfg(test)]
mod credits_tests {
    use super::track_credits;
    use serde_json::json;

    fn payload() -> serde_json::Value {
        json!({"album_id": "1", "tracks": [
            {"id": "158153", "title": "That Old Feeling", "credits": [
                {"role": "Producer", "contributors": [{"name": "Richard Bock", "id": "8021563"}]},
                {"role": "Composer", "contributors": [{"name": "Lew Brown", "id": null}, {"name": "Sammy Fain", "id": null}]},
                {"role": "Empty", "contributors": []}
            ]},
            {"id": "local:track:abc", "title": "Other", "credits": [
                {"role": "Mixer", "contributors": [{"name": "Someone"}]}
            ]}
        ]})
    }

    #[test]
    fn matches_tidal_uri_by_trailing_id() {
        let c = track_credits(&payload(), "tidal:track:8992:534050382:158153", "x");
        assert_eq!(c.len(), 2); // empty role dropped
        assert_eq!(c[1].names, vec!["Lew Brown", "Sammy Fain"]);
    }

    #[test]
    fn matches_local_uri_and_falls_back_to_title() {
        assert_eq!(track_credits(&payload(), "local:track:abc", "")[0].role, "Mixer");
        assert_eq!(track_credits(&payload(), "tidal:track:9", " that old feeling ")[0].role, "Producer");
        assert!(track_credits(&payload(), "tidal:track:9", "nope").is_empty());
    }
}

#[cfg(test)]
mod login_tests {
    use super::tidal_login_url_in;

    #[test]
    fn extracts_login_url() {
        assert_eq!(
            tidal_login_url_in("Please visit https://link.tidal.com/ABCDE to log in.").as_deref(),
            Some("https://link.tidal.com/ABCDE")
        );
        assert_eq!(
            tidal_login_url_in("Please visit http://localhost:8989/login to log in").as_deref(),
            Some("http://localhost:8989/login")
        );
        assert!(tidal_login_url_in("My Albums").is_none());
        assert!(tidal_login_url_in("Please visit  to log in").is_none());
    }
}
