use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    providers::{LyricsProvider, ProviderError, ProviderLyrics, ProviderResult, http::Http},
    types::{Lyrics, LyricsKind},
};
use nd_pdk::lyrics::TrackInfo;
use serde::Deserialize;

const DEFAULT_BASE_URL: &str = "https://unison.betterlyrics.org";
const SEARCH_LIMIT: &str = "50";

pub struct Unison {
    base_url: String,
}

impl Unison {
    pub fn create(params: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self {
            base_url: params.base_url(DEFAULT_BASE_URL),
        })
    }
}

impl LyricsProvider for Unison {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[
            LyricsKind::Ttml,
            LyricsKind::Lrc,
            LyricsKind::Elrc,
            LyricsKind::Plain,
        ]
    }

    fn log_params(&self) -> Vec<(&'static str, String)> {
        vec![("baseUrl", self.base_url.clone())]
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        if !track.has_artist() {
            return Err(ProviderError::other("track has no artist"));
        }

        let mut request = Http::get(format!("{}/lyrics/search", self.base_url))
            .param("song", &track.title)
            .param("artist", track.all_artists(", "))
            .param("duration", track.duration.to_string())
            .param("limit", SEARCH_LIMIT);

        if cfg.require_album_match {
            request = request.param("album", &track.album);
        }

        let response = request.send()?;
        let search: SearchResponse = match response.status {
            200 => response.json("search")?,
            _ => return Err(response.error("the search endpoint")),
        };

        let lyrics = search
            .data
            .into_iter()
            .filter(|result| {
                !cfg.require_album_match
                    || track.matches_album(result.album.as_deref().unwrap_or_default())
            })
            .map(SearchResult::into_lyrics)
            .find(|lyrics| cfg.accepts(lyrics));

        Ok(lyrics.map(Into::into))
    }
}

#[derive(Deserialize)]
struct SearchResponse {
    data: Vec<SearchResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchResult {
    format: Format,
    sync_type: SyncType,
    album: Option<String>,
    lyrics: String,
}

impl SearchResult {
    fn into_lyrics(self) -> Lyrics {
        match (self.format, self.sync_type) {
            (Format::Ttml, _) => Lyrics::Ttml(self.lyrics),
            (Format::Lrc, SyncType::RichSync) => Lyrics::Elrc(self.lyrics),
            (Format::Lrc, _) => Lyrics::Lrc(self.lyrics),
            (Format::Plain, _) => Lyrics::Plain(self.lyrics),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Ttml,
    Lrc,
    Plain,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum SyncType {
    Plain,
    LineSync,
    RichSync,
}
