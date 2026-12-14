use crate::{
    format::{elrc, lrc},
    types::Word,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::read::ZlibDecoder;
use regex::Regex;
use serde::Deserialize;
use std::io::Read;

const MAGIC: &[u8] = b"krc1";
const KEY: [u8; 16] = [
    0x40, 0x47, 0x61, 0x77, 0x5e, 0x32, 0x74, 0x47, 0x51, 0x36, 0x31, 0x2d, 0xce, 0xd2, 0x6e, 0x69,
];
const TRANSLATION: i64 = 1;

pub fn decrypt(content: &str) -> Result<String, String> {
    let payload = STANDARD
        .decode(content)
        .map_err(|e| format!("krc is not valid base64: {e}"))?;
    let body = payload
        .strip_prefix(MAGIC)
        .ok_or("missing the krc1 header")?;
    let body: Vec<u8> = body
        .iter()
        .zip(KEY.iter().cycle())
        .map(|(b, k)| b ^ k)
        .collect();

    let mut krc = String::new();
    ZlibDecoder::new(body.as_slice())
        .read_to_string(&mut krc)
        .map_err(|e| format!("krc inflate failed: {e}"))?;
    Ok(krc)
}

pub fn to_enhanced_lrc(krc: &str) -> String {
    timed_lines(krc)
        .iter()
        .filter_map(|(start, words)| elrc::render_line(*start, words))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn to_lrc(krc: &str) -> String {
    timed_lines(krc)
        .iter()
        .map(|(start, words)| {
            let text: String = words.iter().map(|word| word.text.as_str()).collect();
            lrc::render_line(*start, &text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn translation(krc: &str) -> Result<Option<String>, String> {
    let Some(encoded) = krc
        .lines()
        .find_map(|line| line.trim().strip_prefix("[language:")?.strip_suffix(']'))
        .map(str::trim)
        .filter(|encoded| !encoded.is_empty())
    else {
        return Ok(None);
    };

    let json = STANDARD
        .decode(encoded)
        .map_err(|e| format!("language tag is not valid base64: {e}"))?;
    let tag: LanguageTag = serde_json::from_slice(&json)
        .map_err(|e| format!("language tag is not valid JSON: {e}"))?;

    let Some(translation) = tag
        .content
        .into_iter()
        .find(|track| track.kind == TRANSLATION)
    else {
        return Ok(None);
    };

    let lines = timed_lines(krc);
    if translation.lines.len() != lines.len() {
        return Err(format!(
            "the translation has {} lines but the lyrics have {}",
            translation.lines.len(),
            lines.len()
        ));
    }

    let out: Vec<String> = lines
        .iter()
        .zip(translation.lines)
        .filter_map(|((start, _), pieces)| {
            let text = pieces.concat();
            let text = text.trim();
            (!text.is_empty()).then(|| lrc::render_line(*start, text))
        })
        .collect();

    Ok((!out.is_empty()).then(|| out.join("\n")))
}

/// Lines look like `[start,duration]<offset,duration,0>word...`, word offsets relative to the line.
fn timed_lines(krc: &str) -> Vec<(i64, Vec<Word>)> {
    let line_re = Regex::new(r"^\[(\d+),\d+\](.*)$").unwrap();
    let word_re = Regex::new(r"<(\d+),(\d+),-?\d+>([^<]*)").unwrap();

    krc.lines()
        .filter_map(|line| {
            let (_, [start, words]) = line_re.captures(line.trim())?.extract();
            let start: i64 = start.parse().unwrap_or(0);
            let words = word_re
                .captures_iter(words)
                .map(|word| {
                    let (_, [offset, duration, text]) = word.extract();
                    let start_ms = start + offset.parse::<i64>().unwrap_or(0);
                    Word::new(
                        text,
                        start_ms,
                        start_ms + duration.parse::<i64>().unwrap_or(0),
                    )
                })
                .collect();
            Some((start, words))
        })
        .collect()
}

#[derive(Debug, Deserialize)]
struct LanguageTag {
    #[serde(default)]
    content: Vec<LanguageTrack>,
}

#[derive(Debug, Deserialize)]
struct LanguageTrack {
    #[serde(rename = "type")]
    kind: i64,
    /// One entry per timed line, split in pieces.
    #[serde(default, rename = "lyricContent")]
    lines: Vec<Vec<String>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    #[track_caller]
    fn check_elrc(krc: &str, expected: &str) {
        assert_eq!(to_enhanced_lrc(krc), expected);
    }

    #[track_caller]
    fn check_lrc(krc: &str, expected: &str) {
        assert_eq!(to_lrc(krc), expected);
    }

    #[test]
    fn words_keep_their_times() {
        check_elrc(
            "[0,5890]<0,736,0>foo<736,736,0>bar<1472,736,0>baz",
            "[00:00.00]<00:00.00>foo<00:00.74>bar<00:01.47>baz<00:02.21>",
        );
        check_elrc("[0,1000]<0,500,0>hi", "[00:00.00]<00:00.00>hi<00:00.50>");
    }

    #[test]
    fn lines_keep_their_times() {
        check_elrc(
            "[5890,5900]<0,1180,0>foo<1180,1180,0>：\n[11790,5900]<0,1180,0>bar",
            "[00:05.89]<00:05.89>foo<00:07.07>：<00:08.25>\n[00:11.79]<00:11.79>bar<00:12.97>",
        );
    }

    #[test]
    fn pauses_stay_on_spaces() {
        check_elrc(
            "[129364,6000]<0,464,0>foo <5592,360,0>bar",
            "[02:09.36]<02:09.36>foo<02:09.83> <02:14.96>bar<02:15.32>",
        );
    }

    #[test]
    fn lrc_drops_word_times() {
        check_lrc(
            "[ar:foo]\n[1004,500]<0,250,0>foo <250,250,0>bar\n[154900,0]",
            "[00:01.00]foo bar\n[02:34.90]",
        );
    }

    #[test]
    fn empty_krc_is_empty() {
        check_elrc("", "");
        check_lrc("", "");
    }

    #[track_caller]
    fn check_decrypt(payload: &[u8], expected: Result<&str, &str>) {
        let expected = expected.map(str::to_string).map_err(str::to_string);
        assert_eq!(decrypt(&STANDARD.encode(payload)), expected);
    }

    fn encrypt(krc: &str) -> Vec<u8> {
        let mut zlib = ZlibEncoder::new(Vec::new(), Compression::default());
        zlib.write_all(krc.as_bytes()).unwrap();
        let body = zlib.finish().unwrap();
        let xored = body.iter().zip(KEY.iter().cycle()).map(|(b, k)| b ^ k);
        MAGIC.iter().copied().chain(xored).collect()
    }

    #[test]
    fn krc_payloads_decrypt() {
        check_decrypt(&encrypt("[0,1000]<0,500,0>天"), Ok("[0,1000]<0,500,0>天"));
    }

    #[test]
    fn other_payloads_fail() {
        check_decrypt(b"not a krc payload", Err("missing the krc1 header"));
        check_decrypt(b"", Err("missing the krc1 header"));
    }

    #[track_caller]
    fn check_translation(krc: &str, expected: &str) {
        let krc: Vec<String> = krc
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| match line.strip_prefix("[language:{") {
                Some(json) => {
                    let json = format!("{{{}", json.strip_suffix(']').unwrap());
                    format!("[language:{}]", STANDARD.encode(json))
                }
                None => line.to_string(),
            })
            .collect();

        let actual = match translation(&krc.join("\n")) {
            Ok(translation) => translation.unwrap_or_default(),
            Err(e) => format!("error: {e}"),
        };
        assert_eq!(actual, expected);
    }

    #[test]
    fn translations_follow_lines() {
        check_translation(
            r#"
            [ar:foo]
            [language:{"content":[{"type":0,"lyricContent":[["foo"],["baz"],["qux"]]},{"type":1,"lyricContent":[[" "],["Ba","z"],["Qux"]]}],"version":1}]
            [64,640]<0,485,0>foo
            [1671,1767]<0,469,0>baz
            [3438,2987]<0,202,0>qux
            "#,
            "[00:01.67]Baz\n[00:03.44]Qux",
        );
    }

    #[test]
    fn romanizations_are_ignored() {
        check_translation(
            r#"
            [language:{"content":[{"type":0,"lyricContent":[["foo"],["bar"]]}]}]
            [0,1000]<0,500,0>foo
            [1000,1000]<0,500,0>bar
            "#,
            "",
        );
    }

    #[test]
    fn blank_translations_are_ignored() {
        check_translation(
            r#"
            [language:{"content":[{"type":1,"lyricContent":[[" "],[""],[]]}]}]
            [0,1000]<0,500,0>foo
            [1000,1000]<0,500,0>bar
            [2000,1000]<0,500,0>baz
            "#,
            "",
        );
    }

    #[test]
    fn untagged_lyrics_have_no_translation() {
        check_translation("[0,1000]<0,500,0>foo", "");
        check_translation("[language:]\n[0,1000]<0,500,0>foo", "");
    }

    #[test]
    fn mismatched_line_counts_fail() {
        check_translation(
            r#"
            [language:{"content":[{"type":1,"lyricContent":[["Foo"]]}]}]
            [0,1000]<0,500,0>foo
            [1000,1000]<0,500,0>bar
            "#,
            "error: the translation has 1 lines but the lyrics have 2",
        );
    }

    #[test]
    fn broken_language_tags_fail() {
        check_translation(
            "[language:%%%]\n[0,1000]<0,500,0>foo",
            "error: language tag is not valid base64: Invalid symbol 37, offset 0.",
        );
        check_translation(
            &format!(
                "[language:{}]\n[0,1000]<0,500,0>foo",
                STANDARD.encode("not json")
            ),
            "error: language tag is not valid JSON: expected ident at line 1 column 2",
        );
    }
}
