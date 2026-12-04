use super::{Result, host::get_string};
use extism_pdk::warn;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderParams(BTreeMap<String, String>);

impl ProviderParams {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub fn choice(&self, key: &str) -> Option<String> {
        self.get(key)
            .filter(|value| *value != "none")
            .map(str::to_string)
    }

    pub fn flag(&self, key: &str) -> bool {
        self.get(key) == Some("true")
    }

    /// The `baseUrl` param without trailing slashes, or `default`.
    pub fn base_url(&self, default: &str) -> String {
        let url = self.get("baseUrl").unwrap_or(default);
        url.trim_end_matches('/').to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProviderMode {
    #[default]
    Priority,
    Rotation,
    TypePriority,
    BestSyncLevel,
}

impl ProviderMode {
    pub(super) fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim().to_ascii_lowercase().as_str() {
            "priority" => Some(ProviderMode::Priority),
            "rotation" => Some(ProviderMode::Rotation),
            "type" => Some(ProviderMode::TypePriority),
            "sync" => Some(ProviderMode::BestSyncLevel),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderEntry {
    pub name: String,
    pub params: ProviderParams,
}

impl ProviderEntry {
    pub fn id(&self) -> String {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |bytes: &[u8]| {
            for &byte in bytes {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };

        mix(self.name.as_bytes());
        for (k, v) in &self.params.0 {
            mix(b"\0");
            mix(k.as_bytes());
            mix(b"=");
            mix(v.as_bytes());
        }

        format!("{hash:016x}")
    }
}

pub(super) fn resolve_list() -> Result<Vec<ProviderEntry>> {
    let Some(raw) = get_string("providersList")? else {
        warn!("no providers configured, no lyrics will be fetched");
        return Ok(Vec::new());
    };

    match parse_providers(&raw) {
        Some(providers) if !providers.is_empty() => Ok(providers),
        Some(_) => {
            warn!("providersList has no usable entries, no lyrics will be fetched");
            Ok(Vec::new())
        }
        None => {
            warn!("providersList is not valid JSON, no lyrics will be fetched");
            Ok(Vec::new())
        }
    }
}

fn parse_providers(raw: &str) -> Option<Vec<ProviderEntry>> {
    let rows: Vec<BTreeMap<String, Value>> = serde_json::from_str(raw).ok()?;

    let mut providers = Vec::new();
    for entry in rows.into_iter().filter_map(parse_provider_row) {
        if !providers.contains(&entry) {
            providers.push(entry);
        }
    }

    Some(providers)
}

fn parse_provider_row(mut row: BTreeMap<String, Value>) -> Option<ProviderEntry> {
    let name = row
        .remove("provider")
        .as_ref()
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    let params = row
        .into_iter()
        .filter_map(|(key, value)| {
            let value = match value {
                Value::String(s) => s.trim().to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                Value::Array(items) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(","),
                _ => return None,
            };
            (!value.is_empty()).then_some((key, value))
        })
        .collect();

    Some(ProviderEntry {
        name,
        params: ProviderParams(params),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn entry(name: &str, params: &[(&str, &str)]) -> ProviderEntry {
        ProviderEntry {
            name: name.to_string(),
            params: ProviderParams(
                params
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            ),
        }
    }

    #[track_caller]
    fn check_providers(raw: &str, expected: Option<&[ProviderEntry]>) {
        assert_eq!(
            parse_providers(raw).as_deref(),
            expected,
            "providers from {raw}"
        );
    }

    #[track_caller]
    fn check_flag(row: &str, key: &str, expected: bool) {
        let providers = parse_providers(&format!("[{row}]")).expect("valid JSON");
        assert_eq!(providers[0].params.flag(key), expected, "{key} in {row}");
    }

    #[track_caller]
    fn check_base_url(params: &[(&str, &str)], expected: &str) {
        let entry = entry("lrclib", params);
        assert_eq!(entry.params.base_url("https://default"), expected);
    }

    #[test]
    fn base_url_falls_back_to_the_default() {
        check_base_url(&[], "https://default");
        check_base_url(&[("baseUrl", "http://a:8080")], "http://a:8080");
    }

    #[test]
    fn base_url_drops_trailing_slashes() {
        check_base_url(&[("baseUrl", "http://a/")], "http://a");
        check_base_url(&[("baseUrl", "http://a/api//")], "http://a/api");
    }

    #[test]
    fn providers_keep_their_order() {
        check_providers(
            r#"[{"provider":"lrclib"},{"provider":"lyrics.ovh"}]"#,
            Some(&[entry("lrclib", &[]), entry("lyrics.ovh", &[])]),
        );
    }

    #[test]
    fn params_are_trimmed() {
        check_providers(
            r#"[{"provider":"applemusic","mediaUserToken":" abc ","translationLanguage":"ja"}]"#,
            Some(&[entry(
                "applemusic",
                &[("mediaUserToken", "abc"), ("translationLanguage", "ja")],
            )]),
        );
    }

    #[test]
    fn list_params_are_joined_with_commas() {
        check_providers(
            r#"[{"provider":"lrcmux","sources":["lrclib"," kugou ",""]}]"#,
            Some(&[entry("lrcmux", &[("sources", "lrclib,kugou")])]),
        );
    }

    #[test]
    fn checkboxes_are_flags() {
        let row = r#"{"provider":"kugou","on":true,"off":false}"#;
        check_flag(row, "on", true);
        check_flag(row, "off", false);
        check_flag(row, "missing", false);
    }

    #[test]
    fn blank_params_are_dropped() {
        check_providers(
            r#"[{"provider":"lrclib","baseUrl":"   ","translationLanguage":"","sources":[]}]"#,
            Some(&[entry("lrclib", &[])]),
        );
    }

    #[test]
    fn nameless_providers_are_dropped() {
        check_providers(
            r#"[{"provider":""},{"provider":"  "},{"baseUrl":"http://a"},{"provider":"kugou"}]"#,
            Some(&[entry("kugou", &[])]),
        );
    }

    #[test]
    fn duplicate_providers_are_dropped() {
        check_providers(
            r#"[{"provider":"kugou"},{"provider":"kugou"},{"provider":"netease"}]"#,
            Some(&[entry("kugou", &[]), entry("netease", &[])]),
        );
    }

    #[test]
    fn same_provider_with_different_params_is_kept() {
        check_providers(
            r#"[{"provider":"lrclib","baseUrl":"http://a"},{"provider":"lrclib","baseUrl":"http://b"}]"#,
            Some(&[
                entry("lrclib", &[("baseUrl", "http://a")]),
                entry("lrclib", &[("baseUrl", "http://b")]),
            ]),
        );
    }

    #[test]
    fn malformed_lists_are_rejected() {
        for raw in ["not json", "", "{}", r#"{"provider":"lrclib"}"#, "[1,2]"] {
            check_providers(raw, None);
        }
    }

    #[test]
    fn an_empty_list_is_valid() {
        check_providers("[]", Some(&[]));
    }

    #[test]
    fn different_providers_get_different_ids() {
        let entries = [
            entry("lrclib", &[]),
            entry("kugou", &[]),
            entry("lrclib", &[("baseUrl", "http://a")]),
            entry("lrclib", &[("baseUrl", "http://b")]),
            entry("lrclib", &[("baseUrl", "http://a"), ("timeout", "30")]),
        ];
        let ids: Vec<String> = entries.iter().map(ProviderEntry::id).collect();
        let unique: HashSet<&String> = ids.iter().collect();

        assert_eq!(unique.len(), ids.len(), "ids collided: {ids:?}");
    }
}
