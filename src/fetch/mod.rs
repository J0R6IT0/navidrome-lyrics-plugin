use crate::cache::LyricsCache;
use crate::config::{PluginConfig, ProviderEntry, ProviderMode};
use crate::format::ttml;
use crate::providers::{self, ExtraTrackInfo, LyricsProvider, ProviderError, ProviderLyrics};
use crate::types::{Lyrics, LyricsKind};
use extism_pdk::{info, warn};
use nd_pdk::host::cache;
use nd_pdk::lyrics::TrackInfo;
use ranking::{Rank, Ranker};
use std::cell::Cell;
use std::time::{SystemTime, UNIX_EPOCH};

mod ranking;

const ROTATION_KEY: &str = "rotation:cursor";
const ROTATION_TTL_SECONDS: i64 = 3600;

const RATE_LIMIT_KEY_PREFIX: &str = "ratelimit:";

pub enum Outcome {
    Found(Lyrics),
    NotFound,
    ProviderError,
}

pub fn run(
    track: &TrackInfo,
    extra: &ExtraTrackInfo,
    cfg: &PluginConfig,
    cache: Option<&LyricsCache>,
) -> Outcome {
    Search {
        track,
        extra,
        cfg,
        negative_cache: cache.filter(|_| cfg.enable_negative_cache),
        provider_failed: Cell::new(false),
    }
    .run()
}

struct Search<'a> {
    track: &'a TrackInfo,
    extra: &'a ExtraTrackInfo,
    cfg: &'a PluginConfig,
    negative_cache: Option<&'a LyricsCache<'a>>,
    provider_failed: Cell<bool>,
}

impl Search<'_> {
    fn run(&self) -> Outcome {
        let found = match Ranker::for_mode(self.cfg) {
            Some(ranker) => self.best_of(&ranker),
            None => self
                .prepared_providers()
                .find_map(|prepared| self.fetch_one(&prepared)),
        };

        match found {
            Some(fetched) => Outcome::Found(self.merge_tracks(fetched)),
            None if self.provider_failed.get() => Outcome::ProviderError,
            None => Outcome::NotFound,
        }
    }

    fn best_of(&self, ranker: &Ranker) -> Option<ProviderLyrics> {
        let mut best: Option<(Rank, ProviderLyrics)> = None;

        for prepared in self.prepared_providers() {
            if let Some((current, _)) = &best
                && let Some(ceiling) = ranker.ceiling(prepared.provider.supported_kinds())
                && ceiling >= *current
            {
                info!(
                    "skipping provider '{}': best possible ({}) cannot improve on current {} lyrics",
                    prepared.label,
                    ranker.describe(ceiling),
                    ranker.describe(*current),
                );
                continue;
            }

            let Some(fetched) = self.fetch_one(&prepared) else {
                continue;
            };
            if matches!(fetched.lyrics, Lyrics::Instrumental) {
                return Some(fetched);
            }

            let rank = ranker.rank(&fetched.lyrics);
            if rank.is_censored() {
                info!("provider '{}' returned censored lyrics", prepared.label);
            }
            if best.as_ref().is_none_or(|(current, _)| rank < *current) {
                best = Some((rank, fetched));
            }
            if rank == Rank::BEST {
                break;
            }
        }

        best.map(|(_, fetched)| fetched)
    }

    fn prepared_providers(&self) -> impl Iterator<Item = PreparedProvider> {
        order_providers(self.cfg).filter_map(|entry| self.prepare(entry))
    }

    fn prepare(&self, entry: &ProviderEntry) -> Option<PreparedProvider> {
        let Some(provider) = providers::create(entry) else {
            warn!("unknown provider '{}', skipping", entry.name);
            return None;
        };

        if !provider
            .supported_kinds()
            .iter()
            .any(|&kind| self.cfg.wants(kind))
        {
            return None;
        }

        Some(PreparedProvider {
            label: provider_label(&entry.name, &provider.log_params()),
            id: entry.id(),
            provider,
        })
    }

    fn fetch_one(&self, prepared: &PreparedProvider) -> Option<ProviderLyrics> {
        let PreparedProvider {
            provider,
            label,
            id,
        } = prepared;

        if let Some(time_left) = rate_limit_remaining(id) {
            info!("skipping rate limited provider '{label}', time left: {time_left}s");
            return None;
        }

        if self.is_negative(id) {
            info!("provider '{label}' negative-cached for this track, skipping");
            return None;
        }

        info!("trying provider '{label}'");
        match provider.fetch_lyrics(self.track, self.extra, self.cfg) {
            Ok(Some(fetched)) if !self.cfg.accepts(&fetched.lyrics) => {
                let kind = fetched.lyrics.kind().slug();
                info!("provider '{label}' returned unwanted {kind} lyrics, skipping");
                None
            }
            Ok(Some(mut fetched)) => {
                fetched.lyrics.sanitize(self.cfg);
                if fetched.lyrics.is_empty() {
                    warn!("provider '{label}' returned empty lyrics after sanitization, skipping");
                    self.mark_negative(id);
                    return None;
                }

                let kind = fetched.lyrics.kind().slug();
                info!("provider '{label}' returned {kind} lyrics");
                Some(fetched)
            }
            Ok(None) => {
                info!("provider '{label}' returned no lyrics");
                self.mark_negative(id);
                None
            }
            Err(ProviderError::RateLimited { retry_after_secs }) => {
                info!(
                    "provider '{label}' has been rate limited, backing off for {retry_after_secs}s"
                );
                record_rate_limit(id, retry_after_secs);
                None
            }
            Err(err) => {
                warn!("provider '{label}' failed: {err}");
                self.provider_failed.set(true);
                None
            }
        }
    }

    fn merge_tracks(&self, ProviderLyrics { lyrics, tracks }: ProviderLyrics) -> Lyrics {
        if tracks.is_empty() {
            return lyrics;
        }

        if !self.cfg.wants(LyricsKind::Ttml) {
            info!(
                "leaving out {} translation tracks: ttml is not an enabled lyrics type",
                tracks.len()
            );
            return lyrics;
        }

        if let Some(ttml) = ttml::with_tracks(&lyrics, &tracks) {
            info!("merged translation tracks into ttml lyrics");
            Lyrics::Ttml(ttml)
        } else {
            let kind = lyrics.kind().slug();
            info!("no translation track matched the {kind} lyrics");
            lyrics
        }
    }

    fn is_negative(&self, provider_id: &str) -> bool {
        self.negative_cache
            .is_some_and(|cache| cache.is_negative(&self.track.id, provider_id))
    }

    fn mark_negative(&self, provider_id: &str) {
        let Some(cache) = self.negative_cache else {
            return;
        };

        match cache.write_negative(&self.track.id, provider_id) {
            Ok(()) => info!(
                "cached negative result for track '{}' (provider {provider_id}, ttl {}h)",
                self.track.id, self.cfg.negative_cache_ttl_hours
            ),
            Err(err) => warn!("failed to persist negative cache entry: {err}"),
        }
    }
}

struct PreparedProvider {
    provider: Box<dyn LyricsProvider>,
    label: String,
    id: String,
}

fn provider_label(name: &str, params: &[(&'static str, String)]) -> String {
    if params.is_empty() {
        return name.to_string();
    }

    let joined = params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ");

    format!("{name}({joined})")
}

fn order_providers(cfg: &PluginConfig) -> impl Iterator<Item = &ProviderEntry> {
    let start = match cfg.provider_mode {
        ProviderMode::Rotation => next_rotation_start(cfg.providers.len()),
        ProviderMode::Priority | ProviderMode::TypePriority | ProviderMode::BestSyncLevel => 0,
    };
    let (wrapped, first) = cfg.providers.split_at(start);

    first.iter().chain(wrapped)
}

fn next_rotation_start(len: usize) -> usize {
    let cursor = cache::get_string(ROTATION_KEY)
        .ok()
        .flatten()
        .and_then(|cursor| cursor.parse::<usize>().ok())
        .unwrap_or(0);
    let Some(start) = cursor.checked_rem(len) else {
        return 0;
    };

    let next = (start + 1) % len;
    if let Err(err) = cache::set_string(ROTATION_KEY, &next.to_string(), ROTATION_TTL_SECONDS) {
        warn!("failed to persist rotation cursor: {err}");
    }

    start
}

fn rate_limit_remaining(provider_id: &str) -> Option<i64> {
    let deadline = cache::get_int(&rate_limit_key(provider_id))
        .ok()
        .flatten()?;
    Some(deadline - unix_now())
}

fn record_rate_limit(provider_id: &str, retry_after_secs: i64) {
    let deadline = unix_now().saturating_add(retry_after_secs);

    if let Err(err) = cache::set_int(&rate_limit_key(provider_id), deadline, retry_after_secs) {
        warn!("failed to persist the rate limit for provider {provider_id}: {err}");
    }
}

fn rate_limit_key(provider_id: &str) -> String {
    format!("{RATE_LIMIT_KEY_PREFIX}{provider_id}")
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since_epoch| since_epoch.as_secs().cast_signed())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check_label(name: &str, params: &[(&'static str, &str)], expected: &str) {
        let params: Vec<_> = params.iter().map(|&(k, v)| (k, v.to_string())).collect();

        assert_eq!(provider_label(name, &params), expected);
    }

    #[test]
    fn label_is_the_name_alone_without_params() {
        check_label("kugou", &[], "kugou");
    }

    #[test]
    fn label_lists_params() {
        check_label(
            "lrclib",
            &[("baseUrl", "http://localhost:7592")],
            "lrclib(baseUrl=http://localhost:7592)",
        );
        check_label(
            "lrcmux",
            &[("baseUrl", "http://localhost"), ("sources", "lrclib")],
            "lrcmux(baseUrl=http://localhost, sources=lrclib)",
        );
    }
}
