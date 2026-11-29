use crate::{
    config::{PluginConfig, ProviderEntry},
    types::{Lyrics, LyricsKind, LyricsTrack, TrackKind},
};
use nd_pdk::lyrics::TrackInfo;
use services::{
    AppleMusic, Deezer, Genie, KuGou, LrcRed, Lrclib, Lrcmux, LyricsOvh, NetEase, QQMusic, Stixoi,
    Unison,
};

mod error;
mod http;
mod services;

pub use error::{ProviderError, ProviderResult};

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
        extra: &ExtraTrackInfo,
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

/// Extra track info obtained via matcher.
#[derive(Default)]
pub struct ExtraTrackInfo {
    pub isrc: Option<String>,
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
