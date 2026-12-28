use std::time::Duration;

use super::*;
use crate::id::UserId;

#[test]
fn input_limit() {
    assert!(Args::new(&"a".repeat(MAX_INPUT_LEN)).is_ok());
    let error = Args::new(&"a".repeat(MAX_INPUT_LEN + 1)).unwrap_err();
    assert_eq!(error.argument(), None);
    assert_eq!(
        error.kind(),
        &ArgErrorKind::InputTooLong {
            len: MAX_INPUT_LEN + 1,
            max: MAX_INPUT_LEN
        }
    );
}

#[test]
fn the_longest_message_fits_in_every_script() {
    for text in ["a", "\u{8a9e}", "\u{1f600}"] {
        let message = text.repeat(4000);
        let mut args = Args::new(&message).unwrap();
        assert_eq!(args.string().unwrap(), message);
    }
}

#[test]
fn argument_limit() {
    let input = "a ".repeat(MAX_ARGUMENTS + 1);
    let mut args = Args::new(&input).unwrap();
    for _ in 0..MAX_ARGUMENTS {
        args.string().unwrap();
    }
    let error = args.string().unwrap_err();
    assert_eq!(error.argument(), Some(MAX_ARGUMENTS + 1));
    assert_eq!(
        error.kind(),
        &ArgErrorKind::TooManyArguments { max: MAX_ARGUMENTS }
    );
    // The rest is still available.
    assert_eq!(args.rest(), "a");
}

#[test]
fn tokens_report_spans() {
    let mut args = Args::new(r#"go "a\"b" `c d`"#).unwrap();
    let go = args.token().unwrap().unwrap();
    assert_eq!(
        (go.text(), go.raw(), go.span(), go.is_quoted()),
        ("go", "go", 0..2, false)
    );
    let quoted = args.token().unwrap().unwrap();
    assert_eq!(quoted.text(), "a\"b");
    assert_eq!(quoted.raw(), r#""a\"b""#);
    assert!(quoted.is_quoted());
    let code = args.peek_token().unwrap().unwrap();
    assert_eq!(code.text(), "`c d`");
    assert_eq!(args.arguments_read(), 2);
    assert_eq!(args.token().unwrap(), Some(code));
    assert_eq!(args.token().unwrap(), None);
    assert_eq!(args.arguments_read(), 3);
}

#[test]
fn errors_leave_the_cursor_in_place() {
    let mut args = Args::new(r#"one "two"#).unwrap();
    args.string().unwrap();
    let error = args.string().unwrap_err();
    assert_eq!(error.argument(), Some(2));
    assert_eq!(args.arguments_read(), 1);
    assert_eq!(args.rest(), "\"two");
}

#[test]
fn missing_and_unexpected() {
    let mut args = Args::new("only").unwrap();
    assert_eq!(args.string().unwrap(), "only");
    let error = args.string().unwrap_err();
    assert_eq!(
        error.kind(),
        &ArgErrorKind::Missing {
            expected: "a text argument"
        }
    );
    assert_eq!(error.argument(), Some(2));
    args.finish().unwrap();

    let mut args = Args::new("one two  three ").unwrap();
    args.string().unwrap();
    let error = args.finish().unwrap_err();
    assert_eq!(error.kind(), &ArgErrorKind::Unexpected);
    assert_eq!(error.input(), Some("two  three"));
}

#[test]
fn rest_is_raw_and_trimmed() {
    let mut args = Args::new("  ban   \"spam\" and \\more  \n").unwrap();
    assert_eq!(args.string().unwrap(), "ban");
    assert_eq!(args.remaining(), "\"spam\" and \\more");
    assert_eq!(args.rest(), "\"spam\" and \\more");
    assert_eq!(args.rest(), "");
    assert!(args.is_empty());
}

#[test]
fn reads_code_blocks() {
    let mut args = Args::new("eval ```py\nprint('a b')\n``` `x` plain \"`q`\"").unwrap();
    args.string().unwrap();
    let block = args.code_block().unwrap();
    assert_eq!(
        (block.language(), block.code()),
        (Some("py"), "print('a b')")
    );
    assert_eq!(args.code_block().unwrap().code(), "x");

    let error = args.code_block().unwrap_err();
    assert_eq!(
        error.kind(),
        &ArgErrorKind::Invalid {
            expected: "a code block"
        }
    );
    assert_eq!(error.input(), Some("plain"));
    assert_eq!(args.string().unwrap(), "plain");
    // A quoted code span is text, not a code block.
    assert!(args.code_block().is_err());
    assert_eq!(args.string().unwrap(), "`q`");
}

#[test]
fn code_block_rules() {
    type Parsed<'a> = Option<(&'a str, Option<&'a str>)>;
    let cases: &[(&str, Parsed<'_>)] = &[
        ("`hello world`", Some(("hello world", None))),
        ("` `", Some((" ", None))),
        ("``a ` b``", Some(("a ` b", None))),
        ("``` hi ```", Some((" hi ", None))),
        ("```rust```", Some(("rust", None))),
        ("```rust\nhi```", Some(("hi", Some("rust")))),
        ("```rust  hi```", Some(("rust  hi", None))),
        ("```rust\n\n\nhi\n\n\n```", Some(("hi", Some("rust")))),
        ("```\n  \nhi\n```", Some(("  \nhi", None))),
        (
            "```c#\nusing System;\n```",
            Some(("using System;", Some("c#"))),
        ),
        ("```a:b\nhi\n```", Some(("a:b\nhi", None))),
        ("`code\u{200A}`", Some(("code", None))),
        ("", None),
        ("``", None),
        ("``````", None),
        ("`a`b", None),
        ("`a` `b`", None),
        ("```unclosed", None),
        ("plain", None),
    ];
    for (input, expected) in cases {
        let parsed = CodeBlock::parse(input).map(|block| (block.code(), block.language()));
        assert_eq!(parsed, *expected, "input: {input:?}");
    }
}

#[test]
fn never_panics_on_odd_input() {
    // Multi-byte characters next to every special character.
    let samples = [
        "\u{00fc}\"\u{00fc}",
        "\\\u{00fc}",
        "`\u{00fc}",
        "```\u{00fc}\n```",
        "„\\“",
        "\u{201C}\u{201D}\u{201D}",
        "\\",
        "\"",
        "`",
        "\u{3000}x\u{3000}",
    ];
    for sample in samples {
        let mut args = Args::new(sample).unwrap();
        while let Ok(Some(_)) = args.token() {}
        let _ = CodeBlock::parse(sample);
    }
}

#[test]
fn key_value_pairs_take_quoted_values() {
    let mut args = Args::new("a=1  b=\u{201C}x y\u{201D} c=\"q\\\"uote\" d= e=f=g").unwrap();
    let mut pairs = Vec::new();
    while let Some((key, value)) = args.key_value().unwrap() {
        pairs.push((key, value.into_owned()));
    }
    let expected = [
        ("a", "1"),
        ("b", "x y"),
        ("c", "q\"uote"),
        ("d", ""),
        ("e", "f=g"),
    ];
    let expected: Vec<_> = expected
        .iter()
        .map(|(key, value)| (*key, (*value).to_owned()))
        .collect();
    assert_eq!(pairs, expected);
    assert_eq!(args.arguments_read(), 5);

    for bad in ["plain", "=value"] {
        let mut args = Args::new(bad).unwrap();
        let error = args.key_value().unwrap_err();
        assert!(
            matches!(error.kind(), ArgErrorKind::Invalid { .. }),
            "{bad}"
        );
        assert_eq!(args.arguments_read(), 0);
    }
    let mut args = Args::new("a=\"open").unwrap();
    let error = args.key_value().unwrap_err();
    assert!(matches!(error.kind(), ArgErrorKind::UnclosedQuote { .. }));
}

#[test]
fn an_optional_read_leaves_an_unclosed_quote_to_the_rest() {
    let mut args = Args::new("41771983423143937 \"free nitro\", scam").unwrap();
    assert_eq!(args.greedy::<UserId>().unwrap().len(), 1);
    assert_eq!(args.optional::<Duration>().unwrap(), None);
    assert_eq!(args.arguments_read(), 1);
    // A required argument still says what is wrong.
    let error = args.string().unwrap_err();
    assert!(matches!(error.kind(), ArgErrorKind::UnclosedQuote { .. }));
    assert_eq!(args.rest(), "\"free nitro\", scam");
}
