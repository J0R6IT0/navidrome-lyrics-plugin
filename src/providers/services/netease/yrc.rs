use crate::{format::elrc, types::Word};
use regex::Regex;

/// Lines look like `[start,duration](start,duration,0)word...`, all times absolute.
pub fn to_enhanced_lrc(yrc: &str) -> String {
    let line_re = Regex::new(r"^\[(\d+),\d+\](.*)$").unwrap();
    let word_re = Regex::new(r"\((\d+),(\d+),-?\d+\)([^(]*)").unwrap();

    yrc.lines()
        .filter_map(|line| {
            let (_, [line_start, words]) = line_re.captures(line.trim())?.extract();
            let words: Vec<Word> = word_re
                .captures_iter(words)
                .map(|word| {
                    let (_, [start, duration, text]) = word.extract();
                    let start_ms = start.parse().unwrap_or(0);
                    Word::new(
                        text,
                        start_ms,
                        start_ms + duration.parse::<i64>().unwrap_or(0),
                    )
                })
                .collect();
            elrc::render_line(line_start.parse().unwrap_or(0), &words)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(yrc: &str, expected: &str) {
        assert_eq!(to_enhanced_lrc(yrc), expected);
    }

    #[test]
    fn words_keep_their_times() {
        check(
            "[0,2210](0,736,0)foo(736,736,0)bar(1472,736,0)baz",
            "[00:00.00]<00:00.00>foo<00:00.74>bar<00:01.47>baz<00:02.21>",
        );
    }

    #[test]
    fn lines_keep_their_times() {
        check(
            "[4890,6250](4890,270,0)foo(5160,270,0)：\n[11140,3260](11140,270,0)bar",
            "[00:04.89]<00:04.89>foo<00:05.16>：<00:05.43>\n[00:11.14]<00:11.14>bar<00:11.41>",
        );
    }

    #[test]
    fn json_lines_are_skipped() {
        check(
            "{\"t\":0,\"c\":[{\"tx\":\"foo: \"}]}\n[0,1000](0,500,0)hi",
            "[00:00.00]<00:00.00>hi<00:00.50>",
        );
    }

    #[test]
    fn fullwidth_parens_are_text() {
        check(
            "[0,1000](0,500,0)（foo）",
            "[00:00.00]<00:00.00>（foo）<00:00.50>",
        );
    }

    #[test]
    fn empty_yrc_is_empty() {
        check("", "");
    }
}
