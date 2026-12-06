//! The music catalog, as in the Cyborg Music app: Deezer's public API (no
//! account, no key) gives the songs, artists, albums and playlists with
//! their pictures; innertube.rs then finds the YouTube video that plays a
//! song, when it is about to play.
//!
//! The pages come at once; each picture (Deezer's 250 px) is fetched when
//! the UI first shows it (`Music::cover`).

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How many of each kind a search shows.
const LIMIT: usize = 24;

/// Side of the pictures kept, in pixels (the cards show them up to 220).
const COVER_PX: u32 = 220;

/// One song.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Found {
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub album: String,
    /// Seconds (0 when it is not known).
    #[serde(default)]
    pub duration: u32,
    #[serde(default)]
    pub cover_url: Option<String>,
    /// Deezer's ids (0 when it is not from Deezer): its artist's and its
    /// album's lead to their pages.
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub artist_id: u64,
    #[serde(default)]
    pub album_id: u64,
    /// A song pasted as a link plays from it, not from a search.
    #[serde(default)]
    pub link: Option<String>,
}

impl Found {
    /// The same song, whoever lists it (a like, a playlist, the history).
    pub fn key(&self) -> String {
        match (self.id, &self.link) {
            (0, Some(link)) => link.clone(),
            (0, None) => format!("{} - {}", self.artist, self.title).to_lowercase(),
            (id, _) => format!("dz:{id}"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Artist {
    #[serde(default)]
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub picture_url: Option<String>,
    #[serde(default)]
    pub fans: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Album {
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub artist_id: u64,
    pub cover_url: Option<String>,
    /// The year it came out ("" when not said).
    pub year: String,
    /// Album, single, EP… as Deezer says.
    pub kind: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: u64,
    pub title: String,
    pub picture_url: Option<String>,
    /// Who made it.
    pub by: String,
    pub tracks: u32,
}

/// The start page: what is most played now.
#[derive(Clone, Debug, Default)]
pub struct Home {
    pub tracks: Vec<Found>,
    pub albums: Vec<Album>,
    pub artists: Vec<Artist>,
    pub playlists: Vec<Playlist>,
}

/// What a search found, of every kind.
#[derive(Clone, Debug, Default)]
pub struct Results {
    pub tracks: Vec<Found>,
    pub artists: Vec<Artist>,
    pub albums: Vec<Album>,
    pub playlists: Vec<Playlist>,
}

#[derive(Clone, Debug, Default)]
pub struct ArtistPage {
    pub artist: Artist,
    pub top: Vec<Found>,
    pub albums: Vec<Album>,
    pub related: Vec<Artist>,
}

#[derive(Clone, Debug, Default)]
pub struct AlbumPage {
    pub album: Album,
    pub tracks: Vec<Found>,
}

#[derive(Clone, Debug, Default)]
pub struct PlaylistPage {
    pub playlist: Playlist,
    pub description: String,
    pub tracks: Vec<Found>,
}

fn http() -> &'static reqwest::Client {
    static HTTP: OnceLock<reqwest::Client> = OnceLock::new();
    HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default()
    })
}

fn url(path: &str, params: &[(&str, &str)]) -> Result<reqwest::Url, String> {
    reqwest::Url::parse_with_params(&format!("https://api.deezer.com/{path}"), params)
        .map_err(|e| e.to_string())
}

async fn get(url: reqwest::Url) -> Result<Value, String> {
    let v: Value = http()
        .get(url)
        .send()
        .await
        .map_err(|e| format!("rede: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Deezer: {e}"))?
        .json()
        .await
        .map_err(|e| format!("resposta do Deezer: {e}"))?;
    if let Some(msg) = v.pointer("/error/message").and_then(Value::as_str) {
        return Err(format!("Deezer: {msg}"));
    }
    Ok(v)
}

/// What is most played on Deezer now (songs, albums, artists, playlists).
pub async fn home() -> Result<Home, String> {
    let v = get(url("chart/0", &[("limit", "24")])?).await?;
    Ok(Home {
        tracks: list(&v["tracks"], track),
        albums: list(&v["albums"], album),
        artists: list(&v["artists"], artist),
        playlists: list(&v["playlists"], playlist),
    })
}

/// Songs, artists, albums and playlists for `query`, asked at once.
pub async fn search(query: &str) -> Result<Results, String> {
    let limit = LIMIT.to_string();
    let p = [("q", query), ("limit", limit.as_str())];
    let (t, ar, al, pl) = tokio::join!(
        get(url("search", &p)?),
        get(url("search/artist", &p)?),
        get(url("search/album", &p)?),
        get(url("search/playlist", &p)?),
    );
    // The songs are what a search is for: only their failure is one.
    let t = t?;
    Ok(Results {
        tracks: list(&t, track),
        artists: ar.map(|v| list(&v, artist)).unwrap_or_default(),
        albums: al.map(|v| list(&v, album)).unwrap_or_default(),
        playlists: pl.map(|v| list(&v, playlist)).unwrap_or_default(),
    })
}

/// An artist's page: who, the most played songs, the albums, and artists
/// like this one.
pub async fn artist_page(id: u64) -> Result<ArtistPage, String> {
    let (a, top, albums, related) = tokio::join!(
        get(url(&format!("artist/{id}"), &[])?),
        get(url(&format!("artist/{id}/top"), &[("limit", "20")])?),
        get(url(&format!("artist/{id}/albums"), &[("limit", "60")])?),
        get(url(&format!("artist/{id}/related"), &[("limit", "12")])?),
    );
    let who = artist(&a?).ok_or("Deezer não mandou o artista")?;
    let mut albums: Vec<Album> = albums.map(|v| list(&v, album)).unwrap_or_default();
    for al in &mut albums {
        if al.artist.is_empty() {
            al.artist = who.name.clone();
            al.artist_id = who.id;
        }
    }
    Ok(ArtistPage {
        top: top?.pipe(|v| list(&v, track)),
        albums,
        related: related.map(|v| list(&v, artist)).unwrap_or_default(),
        artist: who,
    })
}

/// An album's page: the album and its songs (each with the album's cover).
pub async fn album_page(id: u64) -> Result<AlbumPage, String> {
    let v = get(url(&format!("album/{id}"), &[])?).await?;
    let al = album(&v).ok_or("Deezer não mandou o álbum")?;
    let tracks = list(&v["tracks"], track)
        .into_iter()
        .map(|mut t| {
            t.album = al.title.clone();
            t.album_id = al.id;
            if t.cover_url.is_none() {
                t.cover_url = al.cover_url.clone();
            }
            t
        })
        .collect();
    Ok(AlbumPage { album: al, tracks })
}

/// A playlist's page: the playlist and its songs.
pub async fn playlist_page(id: u64) -> Result<PlaylistPage, String> {
    let v = get(url(&format!("playlist/{id}"), &[])?).await?;
    let pl = playlist(&v).ok_or("Deezer não mandou a playlist")?;
    Ok(PlaylistPage {
        description: v["description"].as_str().unwrap_or("").trim().to_owned(),
        tracks: list(&v["tracks"], track),
        playlist: pl,
    })
}

/// The artists whose name goes with what was typed so far (Deezer's own
/// order: the best known first).
pub async fn artists(query: &str) -> Result<Vec<Artist>, String> {
    Ok(list(&get(url("search/artist", &[("q", query), ("limit", "5")])?).await?, artist))
}

/// Songs like `artist`'s, the artist's own among them: Deezer's radio of
/// that artist (by id when known, else by name).
pub async fn radio(artist_id: u64, name: &str) -> Result<Vec<Found>, String> {
    let id = if artist_id != 0 {
        artist_id
    } else {
        get(url("search/artist", &[("q", name), ("limit", "1")])?)
            .await?
            .pointer("/data/0/id")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("Deezer não achou o artista \"{name}\""))?
    };
    Ok(list(&get(url(&format!("artist/{id}/radio"), &[("limit", "40")])?).await?, track))
}

/// What the profile suggests: songs like its artists', and artists like
/// them.
#[derive(Clone, Debug, Default)]
pub struct ForYou {
    pub tracks: Vec<Found>,
    pub artists: Vec<Artist>,
}

/// Suggestions from the profile's artists (`seeds`: Deezer id and name):
/// their radios mixed a few songs at a time, and artists like the first
/// ones (none of `seeds`). The songs whose key is in `skip` (played
/// lately) are left out.
pub async fn for_you(seeds: Vec<(u64, String)>, skip: Vec<String>) -> Result<ForYou, String> {
    if seeds.is_empty() {
        return Ok(ForYou::default());
    }
    let radios: Vec<_> = seeds
        .iter()
        .take(8)
        .cloned()
        .map(|(id, name)| tokio::spawn(async move { radio(id, &name).await }))
        .collect();
    let related: Vec<_> = seeds
        .iter()
        .filter(|(id, _)| *id > 0)
        .take(4)
        .map(|(id, _)| {
            let u = url(&format!("artist/{id}/related"), &[("limit", "10")]);
            tokio::spawn(async move { get(u?).await.map(|v| list(&v, artist)) })
        })
        .collect();
    let mut lists = Vec::new();
    let mut failed = None;
    for r in radios {
        match r.await.map_err(|e| e.to_string()).and_then(|x| x) {
            Ok(l) => lists.push(l),
            Err(e) => failed = Some(e),
        }
    }
    if lists.is_empty()
        && let Some(e) = failed
    {
        return Err(e);
    }
    // Round robin: a song of each artist's radio in turn.
    let mut tracks: Vec<Found> = Vec::new();
    let mut seen: Vec<String> = skip;
    for i in 0..40 {
        for l in &lists {
            if let Some(t) = l.get(i)
                && !seen.contains(&t.key())
            {
                seen.push(t.key());
                tracks.push(t.clone());
            }
        }
        if tracks.len() >= 40 {
            break;
        }
    }
    let mut artists: Vec<Artist> = Vec::new();
    let lists: Vec<Vec<Artist>> = {
        let mut out = Vec::new();
        for r in related {
            if let Ok(Ok(l)) = r.await {
                out.push(l);
            }
        }
        out
    };
    for i in 0..10 {
        for l in &lists {
            if let Some(a) = l.get(i)
                && !seeds.iter().any(|(id, n)| *id == a.id || n.eq_ignore_ascii_case(&a.name))
                && !artists.iter().any(|b| b.id == a.id)
            {
                artists.push(a.clone());
            }
        }
    }
    artists.truncate(16);
    Ok(ForYou { tracks, artists })
}

trait Pipe: Sized {
    fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
        f(self)
    }
}
impl Pipe for Value {}

/// The items of `v["data"]` that read as `T`.
fn list<T>(v: &Value, read: fn(&Value) -> Option<T>) -> Vec<T> {
    v["data"]
        .as_array()
        .map(|items| items.iter().filter_map(read).collect())
        .unwrap_or_default()
}

fn text(v: &Value, pointer: &str) -> String {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned()
}

fn picture(v: &Value, pointer: &str) -> Option<String> {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .filter(|u| cover_allowed(u))
        .map(str::to_owned)
}

fn track(t: &Value) -> Option<Found> {
    if t["type"].as_str().is_some_and(|k| k != "track") {
        return None;
    }
    let title = text(t, "/title");
    let artist = text(t, "/artist/name");
    (!title.is_empty() && !artist.is_empty()).then(|| Found {
        title,
        artist,
        album: text(t, "/album/title"),
        duration: t["duration"].as_u64().unwrap_or(0) as u32,
        cover_url: picture(t, "/album/cover_medium"),
        id: t["id"].as_u64().unwrap_or(0),
        artist_id: t.pointer("/artist/id").and_then(Value::as_u64).unwrap_or(0),
        album_id: t.pointer("/album/id").and_then(Value::as_u64).unwrap_or(0),
        link: None,
    })
}

fn artist(a: &Value) -> Option<Artist> {
    let name = text(a, "/name");
    (!name.is_empty()).then(|| Artist {
        id: a["id"].as_u64().unwrap_or(0),
        name,
        picture_url: picture(a, "/picture_medium"),
        fans: a["nb_fan"].as_u64().unwrap_or(0),
    })
}

fn album(a: &Value) -> Option<Album> {
    let title = text(a, "/title");
    let id = a["id"].as_u64()?;
    (!title.is_empty()).then(|| Album {
        id,
        title,
        artist: text(a, "/artist/name"),
        artist_id: a.pointer("/artist/id").and_then(Value::as_u64).unwrap_or(0),
        cover_url: picture(a, "/cover_medium"),
        year: text(a, "/release_date").chars().take(4).collect(),
        kind: text(a, "/record_type"),
    })
}

fn playlist(p: &Value) -> Option<Playlist> {
    let title = text(p, "/title");
    let id = p["id"].as_u64()?;
    (!title.is_empty()).then(|| Playlist {
        id,
        title,
        picture_url: picture(p, "/picture_medium"),
        by: Some(text(p, "/user/name"))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| text(p, "/creator/name")),
        tracks: p["nb_tracks"].as_u64().unwrap_or(0) as u32,
    })
}

/// Whether a picture's address is one the app fetches: Deezer's pictures
/// and YouTube's. A song someone else put in the queue brings its cover's
/// address along, and the app goes to no other place for it.
pub fn cover_allowed(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else {
        return false;
    };
    let host = u.host_str().unwrap_or("");
    u.scheme() == "https"
        && (host == "i.ytimg.com"
            || host == "dzcdn.net"
            || host.ends_with(".dzcdn.net")
            || host == "api.deezer.com")
}

/// A picture, downloaded and shrunk to a square. None when it does not
/// come (or is not from Deezer or YouTube): a plain square shows instead.
pub async fn cover(url: &str) -> Option<Arc<egui::ColorImage>> {
    if !cover_allowed(url) {
        return None;
    }
    let bytes = http().get(url).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?;
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).ok()?;
        if u64::from(img.width()) * u64::from(img.height()) > crate::images::MAX_PIXELS {
            return None;
        }
        let small = img
            .resize_to_fill(COVER_PX, COVER_PX, image::imageops::FilterType::Triangle)
            .to_rgba8();
        Some(Arc::new(egui::ColorImage::from_rgba_unmultiplied(
            [COVER_PX as usize, COVER_PX as usize],
            small.as_raw(),
        )))
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_deezers_songs() {
        let v: Value = serde_json::from_str(
            r#"{"data":[
                {"type":"track","id":7,"title":"Human Nature","duration":246,
                 "artist":{"id":259,"name":"Michael Jackson"},
                 "album":{"id":9,"title":"Thriller","cover_medium":"https://e-cdns-images.dzcdn.net/x/250x250.jpg"}},
                {"type":"track","title":"","artist":{"name":"X"}},
                {"type":"track","title":"Sem capa","artist":{"name":"Y"},"album":{"cover_medium":"http://inseguro"}}
            ],"total":3}"#,
        )
        .unwrap();
        let f = list(&v, track);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].title.as_str(), f[0].artist.as_str(), f[0].duration), ("Human Nature", "Michael Jackson", 246));
        assert_eq!((f[0].id, f[0].artist_id, f[0].album_id), (7, 259, 9));
        assert_eq!(f[0].album, "Thriller");
        assert!(f[0].cover_url.is_some());
        assert!(f[1].cover_url.is_none(), "only https covers");
        assert_eq!(f[0].key(), "dz:7");
    }

    #[test]
    fn reads_deezers_artists_albums_and_playlists() {
        let v: Value = serde_json::from_str(
            r#"{"data":[
                {"id":259,"name":"Michael Jackson","nb_fan":5,"picture_medium":"https://cdn-images.dzcdn.net/images/artist/x/250x250.jpg"},
                {"id":1,"name":" "},
                {"id":2,"name":"Sem foto","picture_medium":"https://evil.example/x.jpg"}
            ]}"#,
        )
        .unwrap();
        let a = list(&v, artist);
        assert_eq!(a.len(), 2);
        assert_eq!((a[0].name.as_str(), a[0].id, a[0].fans), ("Michael Jackson", 259, 5));
        assert!(a[0].picture_url.is_some());
        assert!(a[1].picture_url.is_none(), "pictures only from Deezer");

        let al: Value = serde_json::from_str(
            r#"{"id":9,"title":"Thriller","release_date":"1982-11-30","record_type":"album",
                "artist":{"id":259,"name":"Michael Jackson"},"cover_medium":"https://cdn-images.dzcdn.net/c.jpg"}"#,
        )
        .unwrap();
        let al = album(&al).unwrap();
        assert_eq!((al.year.as_str(), al.artist_id, al.kind.as_str()), ("1982", 259, "album"));

        let pl: Value = serde_json::from_str(
            r#"{"id":3,"title":"Top Brasil","nb_tracks":50,"user":{"name":"Deezer"}}"#,
        )
        .unwrap();
        let pl = playlist(&pl).unwrap();
        assert_eq!((pl.by.as_str(), pl.tracks), ("Deezer", 50));
    }

    #[test]
    fn covers_only_from_deezer_and_youtube() {
        assert!(cover_allowed("https://e-cdns-images.dzcdn.net/images/cover/x/250x250.jpg"));
        assert!(cover_allowed("https://cdn-images.dzcdn.net/images/cover/x/250x250.jpg"));
        assert!(cover_allowed("https://i.ytimg.com/vi/abc/mqdefault.jpg"));
        assert!(!cover_allowed("http://i.ytimg.com/vi/abc/mqdefault.jpg"));
        assert!(!cover_allowed("https://evil.example/dzcdn.net/x.jpg"));
        assert!(!cover_allowed("https://dzcdn.net.evil.example/x.jpg"));
    }
}
