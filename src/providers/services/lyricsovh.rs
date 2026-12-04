use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    providers::{LyricsProvider, ProviderError, ProviderLyrics, ProviderResult, http::Http},
    types::{Lyrics, LyricsKind},
};
use nd_pdk::lyrics::TrackInfo;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;

const DEFAULT_BASE_URL: &str = "https://api.lyrics.ovh";

pub struct LyricsOvh {
    base_url: String,
}

impl LyricsOvh {
    pub fn create(params: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self {
            base_url: params.base_url(DEFAULT_BASE_URL),
        })
    }
}

impl LyricsProvider for LyricsOvh {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[LyricsKind::Plain]
    }

    fn log_params(&self) -> Vec<(&'static str, String)> {
        vec![("baseUrl", self.base_url.clone())]
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        _cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        let Some(artist) = track.first_artist() else {
            return Err(ProviderError::other("track has no artist"));
        };

        let url = format!(
            "{}/v1/{}/{}",
            self.base_url,
            utf8_percent_encode(artist, NON_ALPHANUMERIC),
            utf8_percent_encode(&track.title, NON_ALPHANUMERIC),
        );
        let response = Http::get(url).send()?;

        match response.status {
            200 => {
                let found: LyricsResponse = response.json("lyrics")?;
                Ok(Some(Lyrics::Plain(found.lyrics).into()))
            }
            400 | 404 => Ok(None),
            _ => Err(response.error("the lyrics endpoint")),
        }
    }
}

#[derive(Deserialize)]
struct LyricsResponse {
    lyrics: String,
}
