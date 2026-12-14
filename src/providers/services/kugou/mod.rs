use super::ChineseTranslation;
use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    format::lrc,
    providers::{LyricsProvider, ProviderError, ProviderLyrics, ProviderResult, http::Http},
    types::{Lyrics, LyricsKind},
};
use extism_pdk::{info, warn};
use nd_pdk::lyrics::TrackInfo;
use serde::Deserialize;
use std::time::Duration;

mod krc;

const SEARCH_URL: &str = "http://mobilecdn.kugou.com/api/v3/search/song";
const LYRICS_SEARCH_URL: &str = "https://lyrics.kugou.com/search";
const DOWNLOAD_URL: &str = "https://lyrics.kugou.com/download";

pub struct KuGou {
    translation: ChineseTranslation,
}

impl KuGou {
    pub fn create(params: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self {
            translation: ChineseTranslation::from_params(params),
        })
    }
}

impl LyricsProvider for KuGou {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[LyricsKind::Lrc, LyricsKind::Elrc]
    }

    fn log_params(&self) -> Vec<(&'static str, String)> {
        self.translation.log_params()
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        let Some(artist) = track.first_artist() else {
            return Err(ProviderError::other("track has no artist"));
        };

        let candidates = match search_songs(format!("{} {artist}", track.title))?
            .into_iter()
            .find(|song| song.matches(track, cfg))
        {
            Some(song) if song.is_instrumental() => {
                info!("kugou: track is instrumental");
                return Ok(Some(Lyrics::Instrumental.into()));
            }
            Some(song) => search_lyrics([("hash", song.hash)])?
                .into_iter()
                .map(|candidate| candidate.or_duration(song.duration_secs * 1000))
                .collect(),
            None if cfg.require_album_match => return Ok(None),
            None => {
                let keyword = format!("{artist} - {}", track.title);
                let duration_ms = track.duration().as_millis().to_string();
                search_lyrics([("keyword", keyword), ("duration", duration_ms)])?
            }
        };

        let Some(candidate) = candidates
            .into_iter()
            .find(|candidate| candidate.matches(track, cfg))
        else {
            return Ok(None);
        };

        let krc = download_krc(&candidate)?;
        let lrc = krc::to_lrc(&krc);

        if lrc::is_instrumental(&lrc) {
            info!("kugou: the lyrics mark the track as instrumental");
            return Ok(Some(Lyrics::Instrumental.into()));
        }

        let preferred = cfg
            .lyrics_type_priority
            .iter()
            .find(|kind| self.supported_kinds().contains(kind));
        let lyrics = match preferred {
            Some(LyricsKind::Elrc) => Lyrics::Elrc(krc::to_enhanced_lrc(&krc)),
            _ => Lyrics::Lrc(lrc),
        };

        Ok(Some(self.translation.add(cfg, lyrics, || {
            krc::translation(&krc)
                .inspect_err(|e| warn!("kugou: ignoring the translation: {e}"))
                .ok()
                .flatten()
        })))
    }
}

fn search_songs(keyword: String) -> ProviderResult<Vec<Song>> {
    let response = Http::get(SEARCH_URL)
        .browser()
        .param("keyword", keyword)
        .param("pagesize", "10")
        .send()?;

    match response.status {
        200 => Ok(response
            .json::<SearchResponse>("song search")?
            .data
            .info
            .into_iter()
            .flat_map(|mut song| {
                let group = std::mem::take(&mut song.group);
                std::iter::once(song).chain(group)
            })
            .collect()),
        _ => Err(response.error("song search endpoint")),
    }
}

fn search_lyrics(
    query: impl IntoIterator<Item = (&'static str, String)>,
) -> ProviderResult<Vec<Candidate>> {
    let mut request = Http::get(LYRICS_SEARCH_URL)
        .browser()
        .param("ver", "1")
        .param("man", "yes");
    for (name, value) in query {
        request = request.param(name, value);
    }

    let response = request.send()?;
    match response.status {
        200 => Ok(response
            .json::<LyricsSearchResponse>("lyrics search")?
            .candidates),
        _ => Err(response.error("lyrics search endpoint")),
    }
}

fn download_krc(candidate: &Candidate) -> ProviderResult<String> {
    let response = Http::get(DOWNLOAD_URL)
        .browser()
        .param("ver", "1")
        .param("fmt", "krc")
        .param("id", &candidate.id)
        .param("accesskey", &candidate.accesskey)
        .send()?;

    if response.status != 200 {
        return Err(response.error("download endpoint"));
    }

    let download: DownloadResponse = response.json("download")?;
    if download.content.is_empty() {
        return Err(ProviderError::other(format!(
            "download failed: {}",
            download.info
        )));
    }

    krc::decrypt(&download.content)
        .map_err(|e| ProviderError::other(format!("failed to decode the krc lyrics: {e}")))
}

/// KuGou writes many Korean and Japanese names in Chinese characters or romanized.
fn names_match(track: &TrackInfo, title: &str, artist: &str) -> bool {
    let tagged_artist_has_cjk = track.artists.iter().any(|a| has_cjk(&a.name));

    (has_cjk(&track.title) || has_cjk(title) || track.matches_title(title))
        && (tagged_artist_has_cjk || has_cjk(artist) || track.matches_artist(artist))
}

fn has_cjk(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '\u{3040}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}'))
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    data: SearchData,
}

#[derive(Debug, Deserialize)]
struct SearchData {
    #[serde(default)]
    info: Vec<Song>,
}

#[derive(Debug, Deserialize)]
struct Song {
    hash: String,
    #[serde(default, rename = "songname")]
    title: String,
    #[serde(default, rename = "singername")]
    artist: String,
    #[serde(default)]
    album_name: String,
    #[serde(default, rename = "duration")]
    duration_secs: u64,
    trans_param: Option<TransParam>,
    /// The same song on other albums.
    #[serde(default)]
    group: Vec<Song>,
}

impl Song {
    fn matches(&self, track: &TrackInfo, cfg: &PluginConfig) -> bool {
        track.matches_duration(
            Duration::from_secs(self.duration_secs),
            cfg.duration_tolerance,
        ) && (!cfg.require_album_match || track.matches_album(&self.album_name))
            && names_match(track, &self.title, &self.artist)
    }

    fn is_instrumental(&self) -> bool {
        self.trans_param
            .as_ref()
            .is_some_and(|param| param.language == "纯音乐")
    }
}

#[derive(Debug, Deserialize)]
struct TransParam {
    #[serde(default)]
    language: String,
}

#[derive(Debug, Deserialize)]
struct LyricsSearchResponse {
    #[serde(default)]
    candidates: Vec<Candidate>,
}

#[derive(Debug, Deserialize)]
struct Candidate {
    id: String,
    accesskey: String,
    #[serde(default, rename = "song")]
    title: String,
    #[serde(default, rename = "singer")]
    artist: String,
    #[serde(default, rename = "duration")]
    duration_ms: u64,
}

impl Candidate {
    fn matches(&self, track: &TrackInfo, cfg: &PluginConfig) -> bool {
        track.matches_duration(
            Duration::from_millis(self.duration_ms),
            cfg.duration_tolerance,
        ) && names_match(track, &self.title, &self.artist)
    }

    // Some hash results have no duration (0).
    fn or_duration(mut self, duration_ms: u64) -> Self {
        if self.duration_ms == 0 {
            self.duration_ms = duration_ms;
        }
        self
    }
}

#[derive(Debug, Deserialize)]
struct DownloadResponse {
    #[serde(default)]
    info: String,
    #[serde(default)]
    content: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use nd_pdk::types::ArtistRef;

    fn track(title: &str, artist: &str, duration: f32) -> TrackInfo {
        TrackInfo {
            title: title.to_string(),
            artists: vec![ArtistRef {
                name: artist.to_string(),
                ..ArtistRef::default()
            }],
            duration,
            ..TrackInfo::default()
        }
    }

    #[track_caller]
    fn check_names(tags: (&str, &str), found: (&str, &str), expected: bool) {
        assert_eq!(
            names_match(&track(tags.0, tags.1, 0.0), found.0, found.1),
            expected,
            "{tags:?} {found:?}"
        );
    }

    #[track_caller]
    fn check_pick(
        tags: (&str, &str, f32),
        song_secs: Option<u64>,
        found: &[(&str, &str, u64)],
        expected: Option<usize>,
    ) {
        let track = track(tags.0, tags.1, tags.2);
        let picked = found
            .iter()
            .enumerate()
            .map(|(i, (song, singer, duration))| {
                serde_json::from_value::<Candidate>(serde_json::json!({
                    "id": i.to_string(),
                    "accesskey": "",
                    "song": song,
                    "singer": singer,
                    "duration": duration,
                }))
                .unwrap()
            })
            .map(|candidate| match song_secs {
                Some(secs) => candidate.or_duration(secs * 1000),
                None => candidate,
            })
            .find(|candidate| candidate.matches(&track, &PluginConfig::default()));

        assert_eq!(
            picked.map(|candidate| candidate.id),
            expected.map(|i| i.to_string()),
            "{tags:?}"
        );
    }

    #[test]
    fn latin_names_must_match() {
        check_names(
            ("Shape of You", "Ed Sheeran"),
            ("Shape of You", "Ed Sheeran"),
            true,
        );
        check_names(
            ("Shape of You", "Ed Sheeran"),
            ("Shape Of You Ed Sheeran", "Heavenly Harmony"),
            false,
        );
        check_names(
            ("Jingle Bells", "Frank Sinatra"),
            ("Adeste Fideles", "Frank Sinatra"),
            false,
        );
    }

    #[test]
    fn cjk_names_are_skipped() {
        check_names(("晴天", "周杰倫"), ("晴天", "周杰伦"), true);
        check_names(("擱淺", "周杰倫"), ("搁浅", "周杰伦"), true);
        check_names(("With", "리센느"), ("With", "RESCENE"), true);
        check_names(
            ("Only Lover", "TAEYEON"),
            ("Only Lover", "太妍 (태연)"),
            true,
        );
        check_names(
            ("ELEVEN", "IVE"),
            ("ELEVEN (万人合唱版)", "Purple W"),
            false,
        );
    }

    #[test]
    fn wrong_versions_are_skipped() {
        check_pick(
            ("花束", "back number", 286.053),
            Some(286),
            &[
                ("花束", "back number", 187_977),
                ("花束", "back number", 285_857),
            ],
            Some(1),
        );
    }

    #[test]
    fn hash_results_inherit_durations() {
        check_pick(
            ("Drip", "에이티즈", 181.791),
            Some(182),
            &[("Drip", "ATEEZ", 0)],
            Some(0),
        );
    }

    #[test]
    fn keyword_results_need_durations() {
        check_pick(
            ("Drip", "에이티즈", 181.791),
            None,
            &[("Drip", "ATEEZ", 0)],
            None,
        );
    }
}
