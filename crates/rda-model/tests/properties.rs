//! Rules that hold for every input, tried with random ones.

use std::borrow::Cow;

use proptest::prelude::*;
use rda_model::format::{
    MIN_SPLIT_LIMIT, escape_markdown, escape_mentions, safe, split_message, strip_markdown,
    truncate,
};
use rda_model::timestamp::Timestamp;
use rda_model::utils::args::Args;

/// 0000-01-01 to 9999-12-31, in Unix milliseconds.
const YEARS: std::ops::RangeInclusive<i64> = -62_167_219_200_000..=253_402_300_799_999;

/// Text of pieces that mean something to the code under test.
fn text_of(pieces: &'static [&'static str]) -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(pieces), 0..40).prop_map(|parts| parts.concat())
}

const WORDS: &[&str] = &[
    "a",
    "bc",
    "word",
    "Über",
    "😀",
    " ",
    "  ",
    "\n",
    "\n\n",
    "\t",
    ".",
    "a_very_long_word_of_text",
];

const MARKDOWN: &[&str] = &[
    "a", "b c", " ", "\n", "*", "**", "_", "__", "~~", "||", "`", "``", "```", "\\", "#", "# ",
    "-", "- ", "-# ", ">", "> ", ">>> ", "[", "]", "(", ")", "1", "1. ", ".", "!", ":", "<", "é",
];

const PINGS: &[&str] = &[
    "@",
    "everyone",
    "here",
    "<",
    ">",
    "&",
    "!",
    "123456789012345678",
    "\\",
    "*",
    "_",
    " ",
    "\n",
    "https://",
    "example.com/",
    "@everyone",
    "<@123456789012345678>",
    "`",
    "a",
];

/// The characters that are left when white space is taken out.
fn visible(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_timestamp_is_read_back_as_written(millis in YEARS) {
        let time = Timestamp::from_unix_millis(millis).unwrap();
        prop_assert_eq!(Timestamp::parse(&time.to_string()), Ok(time));
    }

    #[test]
    fn timestamps_sort_like_their_text(a in YEARS, b in YEARS) {
        let (a, b) = (Timestamp::from_unix_millis(a).unwrap(), Timestamp::from_unix_millis(b).unwrap());
        prop_assert_eq!(a.cmp(&b), a.to_string().cmp(&b.to_string()));
    }

    #[test]
    fn an_offset_names_the_same_instant(
        millis in -62_000_000_000_000i64..253_000_000_000_000,
        minutes in -1439i64..=1439,
    ) {
        // The local time of the offset, written as if it were UTC.
        let local = Timestamp::from_unix_millis(millis + minutes * 60_000).unwrap().to_string();
        let sign = if minutes < 0 { '-' } else { '+' };
        let (hours, rest) = (minutes.abs() / 60, minutes.abs() % 60);
        let text = local.replace("+00:00", &format!("{sign}{hours:02}:{rest:02}"));
        prop_assert_eq!(Timestamp::parse(&text), Ok(Timestamp::from_unix_millis(millis).unwrap()));
    }

    #[test]
    fn split_messages_fit_and_keep_every_word(
        text in text_of(WORDS),
        limit in MIN_SPLIT_LIMIT..80,
    ) {
        let chunks = split_message(&text, limit);
        for chunk in &chunks {
            prop_assert!(chunk.chars().count() <= limit, "{chunk:?}");
            prop_assert!(!chunk.trim().is_empty() || text.trim().is_empty(), "blank: {chunks:?}");
        }
        prop_assert_eq!(visible(&chunks.concat()), visible(&text));
    }

    #[test]
    fn split_code_blocks_fit_and_are_closed(
        before in text_of(WORDS),
        code in text_of(WORDS),
        after in text_of(WORDS),
        limit in MIN_SPLIT_LIMIT..80,
    ) {
        let text = format!("{before}```rs\n{code}```{after}");
        for chunk in split_message(&text, limit) {
            prop_assert!(chunk.chars().count() <= limit, "{chunk:?}");
            prop_assert_eq!(chunk.matches("```").count() % 2, 0, "{:?}", chunk);
            prop_assert!(!chunk.trim().is_empty());
            // The language stays with the fence.
            prop_assert!(!chunk.starts_with("rs") && !chunk.contains("```\nrs"), "{chunk:?}");
        }
    }

    #[test]
    fn truncated_text_fits_and_is_a_beginning(text in text_of(WORDS), max in 0usize..60) {
        let short = truncate(&text, max);
        prop_assert!(short.chars().count() <= max);
        match short {
            Cow::Borrowed(short) => prop_assert!(short == text || short.is_empty()),
            Cow::Owned(short) => prop_assert!(text.starts_with(short.strip_suffix('…').unwrap())),
        }
    }

    #[test]
    fn escaped_markdown_shows_as_typed(text in text_of(MARKDOWN)) {
        let escaped = escape_markdown(&text);
        prop_assert_eq!(strip_markdown(&escaped), text, "{}", escaped);
    }

    #[test]
    fn safe_text_cannot_ping(text in text_of(PINGS)) {
        for safe in [safe(&text), escape_mentions(&text)] {
            prop_assert!(!safe.contains("@everyone") && !safe.contains("@here"), "{safe:?}");
            prop_assert!(!safe.contains("<@1") && !safe.contains("<@!1") && !safe.contains("<@&1"), "{safe:?}");
        }
    }

    #[test]
    fn arguments_come_back_as_written(words in prop::collection::vec("[a-zA-Z0-9 .,<>@]{1,12}", 0..10)) {
        let input: String = words.iter().map(|word| format!("\"{word}\" ")).collect();
        let mut args = Args::new(&input).unwrap();
        for word in &words {
            prop_assert_eq!(args.string().unwrap(), word.as_str());
        }
        prop_assert!(args.is_empty());
        prop_assert!(args.finish().is_ok());
    }

    #[test]
    fn reading_arguments_always_gets_on(text in text_of(&["a", "\"", "'", "\\", " ", "“", "”", "`", "```", "\n", "=", "é"])) {
        let mut args = Args::new(&text).unwrap();
        let mut read = 0;
        while let Ok(Some(token)) = args.token() {
            prop_assert_eq!(&text[token.span()], token.raw());
            read += 1;
            prop_assert!(read <= text.len(), "stuck in {text:?}");
        }
        prop_assert!(text.ends_with(args.remaining().trim_end()) || text.contains(args.remaining()));
    }
}
