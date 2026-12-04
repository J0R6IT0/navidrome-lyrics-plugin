use crate::{
    config::{PluginConfig, ProviderEntry},
    types::{Lyrics, LyricsKind, LyricsTrack, TrackKind},
};
use extism_pdk::info;
use nd_pdk::{host::cache, lyrics::TrackInfo};
use services::{
    AppleMusic, Deezer, Genie, KuGou, LrcRed, Lrclib, Lrcmux, LyricsOvh, NetEase, QQMusic, Stixoi,
    Unison,
};

mod http;
mod services;

const DEFAULT_RETRY_AFTER_SECS: i64 = 60;
const MIN_RETRY_AFTER_SECS: i64 = 1;
const MAX_RETRY_AFTER_SECS: i64 = 24 * 3600;

pub fn create(entry: &ProviderEntry) -> Option<Box<dyn LyricsProvider>> {
    let create = match entry.name.as_str() {
        "lrclib" => Lrclib::create,
        "lyrics.ovh" => LyricsOvh::create,
        "lrcmux" => Lrcmux::create,
        "kugou" => KuGou::create,
        "netease" => NetEase::create,
        "qqmusic" => QQMusic::create,
        "applemusic" => AppleMusic::create,
        "stixoi" => Stixoi::create,
        "genie" => Genie::create,
        "lrc.red" => LrcRed::create,
        "unison" => Unison::create,
        "deezer" => Deezer::create,
        _ => return None,
    };
    Some(create(&entry.params))
}

pub trait LyricsProvider {
    fn supported_kinds(&self) -> &'static [LyricsKind];

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>>;

    /// Configuration parameters worth including in logs, as `(key, value)` pairs.
    /// Never return a token, cookie or any other credential here.
    fn log_params(&self) -> Vec<(&'static str, String)> {
        Vec::new()
    }
}

/// Lyrics plus extra tracks (e.g. translations) to merge into a single TTML.
pub struct ProviderLyrics {
    pub lyrics: Lyrics,
    pub tracks: Vec<LyricsTrack>,
}

impl ProviderLyrics {
    fn with_translation(mut self, lrc: String, lang: String) -> Self {
        self.tracks.push(LyricsTrack {
            kind: TrackKind::Translation,
            lang,
            lrc,
        });
        self
    }
}

impl From<Lyrics> for ProviderLyrics {
    fn from(lyrics: Lyrics) -> Self {
        Self {
            lyrics,
            tracks: Vec::new(),
        }
    }
}

pub type ProviderResult<T> = Result<T, ProviderError>;

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("rate limited, retry in {retry_after_secs}s")]
    RateLimited { retry_after_secs: i64 },

    #[error("{0}")]
    Other(String),
}

impl ProviderError {
    pub fn other(message: impl Into<String>) -> Self {
        Self::Other(message.into())
    }

    pub fn rate_limited(retry_after_secs: Option<i64>) -> Self {
        Self::RateLimited {
            retry_after_secs: retry_after_secs
                .unwrap_or(DEFAULT_RETRY_AFTER_SECS)
                .clamp(MIN_RETRY_AFTER_SECS, MAX_RETRY_AFTER_SECS),
        }
    }
}

enum TokenError {
    Rejected,
    Other(ProviderError),
}

impl From<ProviderError> for TokenError {
    fn from(error: ProviderError) -> Self {
        TokenError::Other(error)
    }
}

fn with_cached_token<T>(
    cache_key: &str,
    ttl_secs: i64,
    fetch: impl Fn() -> ProviderResult<String>,
    mut call: impl FnMut(&str) -> Result<T, TokenError>,
) -> ProviderResult<T> {
    let refresh = || -> ProviderResult<String> {
        info!("{cache_key}: fetching a fresh token");
        let token = fetch()?;
        let _ = cache::set_string(cache_key, &token, ttl_secs);
        Ok(token)
    };

    let token = match cache::get_string(cache_key) {
        Ok(Some(token)) => token,
        _ => refresh()?,
    };

    let result = match call(&token) {
        Err(TokenError::Rejected) => {
            info!("{cache_key}: token rejected, refreshing");
            call(&refresh()?)
        }
        result => result,
    };

    result.map_err(|error| match error {
        TokenError::Rejected => {
            ProviderError::other("authorization failed even after refreshing the token")
        }
        TokenError::Other(error) => error,
    })
}
