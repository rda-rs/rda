use super::*;
use crate::utils::args::Args;

const ID: u64 = 80351110224678912;

fn invalid<T: FromArg>() -> ArgErrorKind {
    ArgErrorKind::Invalid {
        expected: T::EXPECTED,
    }
}

fn out_of_range<T: FromArg>() -> ArgErrorKind {
    ArgErrorKind::OutOfRange {
        expected: T::EXPECTED,
    }
}

#[test]
fn integers() {
    assert_eq!(i64::from_arg("42"), Ok(42));
    assert_eq!(i64::from_arg("-42"), Ok(-42));
    assert_eq!(i64::from_arg("+7"), Ok(7));
    assert_eq!(u8::from_arg("255"), Ok(255));
    assert_eq!(u8::from_arg("256"), Err(out_of_range::<u8>()));
    assert_eq!(u32::from_arg("-1"), Err(out_of_range::<u32>()));
    assert_eq!(i8::from_arg("-129"), Err(out_of_range::<i8>()));
    assert_eq!(
        u64::from_arg("99999999999999999999999"),
        Err(out_of_range::<u64>())
    );
    for text in ["", "-", "+", "ten", "1.5", "1_000", "0x10", " 1", "١٢"] {
        assert_eq!(i64::from_arg(text), Err(invalid::<i64>()), "{text:?}");
    }
    assert_eq!(i32::EXPECTED, "an integer");
    assert_eq!(u32::EXPECTED, "a non-negative integer");
}

#[test]
fn floats() {
    assert_eq!(f64::from_arg("2.5"), Ok(2.5));
    assert_eq!(f64::from_arg("-1"), Ok(-1.0));
    assert_eq!(f64::from_arg("1e3"), Ok(1000.0));
    assert_eq!(f32::from_arg("1e39"), Err(out_of_range::<f32>()));
    for text in ["", "inf", "-infinity", "NaN", "abc", "1,5"] {
        assert_eq!(f64::from_arg(text), Err(invalid::<f64>()), "{text:?}");
    }
}

#[test]
fn bools() {
    for text in ["yes", "Y", "TRUE", "t", "1", "on", "Enable", "enabled"] {
        assert_eq!(bool::from_arg(text), Ok(true), "{text:?}");
    }
    for text in ["no", "N", "False", "f", "0", "OFF", "disable", "disabled"] {
        assert_eq!(bool::from_arg(text), Ok(false), "{text:?}");
    }
    for text in ["", "ja", "maybe", "2"] {
        assert_eq!(bool::from_arg(text), Err(invalid::<bool>()), "{text:?}");
    }
}

#[test]
fn ids_from_mentions_and_raw_ids() {
    let user = UserId::new(ID).unwrap();
    assert_eq!(UserId::from_arg("<@80351110224678912>"), Ok(user));
    assert_eq!(UserId::from_arg("<@!80351110224678912>"), Ok(user));
    assert_eq!(UserId::from_arg("80351110224678912"), Ok(user));
    let channel = ChannelId::new(ID).unwrap();
    assert_eq!(ChannelId::from_arg("<#80351110224678912>"), Ok(channel));
    assert_eq!(ChannelId::from_arg("80351110224678912"), Ok(channel));
    let role = RoleId::new(ID).unwrap();
    assert_eq!(RoleId::from_arg("<@&80351110224678912>"), Ok(role));
    assert_eq!(
        GuildId::from_arg("80351110224678912").map(GuildId::get),
        Ok(ID)
    );
    assert_eq!(
        MessageId::from_arg("80351110224678912").map(MessageId::get),
        Ok(ID)
    );

    let not_users = [
        "<@&80351110224678912>",
        "<#80351110224678912>",
        "<@80351110224678912",
        "@80351110224678912>",
        "<@ 80351110224678912>",
        "<@!!80351110224678912>",
        "<@$80351110224678912>",
        "<@00000000000000000>",
        "12345",
        "123456789012345678901",
        "99999999999999999999",
        "+80351110224678912",
        "someone",
    ];
    for text in not_users {
        assert_eq!(UserId::from_arg(text), Err(invalid::<UserId>()), "{text:?}");
    }
    assert!(RoleId::from_arg("<@80351110224678912>").is_err());
    assert!(ChannelId::from_arg("<@&80351110224678912>").is_err());
    assert!(GuildId::from_arg("<#80351110224678912>").is_err());
}

#[test]
fn mentions() {
    let mention = Mention::from_arg("<@!80351110224678912>").unwrap();
    assert_eq!(mention.user(), UserId::new(ID));
    assert_eq!(
        Mention::from_arg("<@&80351110224678912>").unwrap().role(),
        RoleId::new(ID)
    );
    assert_eq!(
        Mention::from_arg("<#80351110224678912>").unwrap().channel(),
        ChannelId::new(ID)
    );
    assert_eq!(
        Mention::from_arg("80351110224678912"),
        Err(invalid::<Mention>())
    );
}

#[test]
fn custom_emojis() {
    let emoji = CustomEmoji::parse("<:mm_Lol2:216154654256398347>").unwrap();
    assert_eq!(
        (emoji.name(), emoji.id().get(), emoji.animated()),
        ("mm_Lol2", 216154654256398347, false)
    );
    assert_eq!(emoji.to_string(), "<:mm_Lol2:216154654256398347>");
    assert_eq!(
        EmojiId::from_arg("<a:wave:392938283556143104>").map(EmojiId::get),
        Ok(392938283556143104)
    );
    assert_eq!(
        EmojiId::from_arg("392938283556143104").map(EmojiId::get),
        Ok(392938283556143104)
    );
    let not_emojis = [
        "<::216154654256398347>",
        "<:has space:216154654256398347>",
        "<:dash-name:216154654256398347>",
        "<b:name:216154654256398347>",
        "<a:name:12>",
        "<:name:216154654256398347",
        "<:name>",
        ":name:",
        "\u{1F600}",
    ];
    for text in not_emojis {
        assert_eq!(CustomEmoji::parse(text), None, "{text:?}");
    }
    let long = format!("<:{}:216154654256398347>", "a".repeat(33));
    assert_eq!(CustomEmoji::parse(&long), None);
    let longest = format!("<:{}:216154654256398347>", "a".repeat(32));
    assert!(CustomEmoji::parse(&longest).is_some());
}

#[test]
fn durations() {
    let cases = [
        ("90s", 90),
        ("10m", 600),
        ("1h30m", 5400),
        ("1h 30m", 5400),
        ("2D 12H", 216_000),
        ("1w", 604_800),
        ("3 days", 259_200),
        ("1 hour 5 minutes 7 seconds", 3907),
        ("0s", 0),
    ];
    for (text, seconds) in cases {
        assert_eq!(
            Duration::from_arg(text),
            Ok(Duration::from_secs(seconds)),
            "{text:?}"
        );
    }
    for text in [
        "",
        "10",
        "m",
        "1y",
        "1.5h",
        "-1h",
        "1h-30m",
        "1 h x",
        "10minutesx",
    ] {
        assert_eq!(
            Duration::from_arg(text),
            Err(invalid::<Duration>()),
            "{text:?}"
        );
    }
    assert_eq!(
        Duration::from_arg("99999999999999999999s"),
        Err(out_of_range::<Duration>())
    );
    assert_eq!(
        Duration::from_arg("18446744073709551615w"),
        Err(out_of_range::<Duration>())
    );
}

#[test]
fn typed_reads_on_args() {
    let mut args = Args::new("5 x <@80351110224678912> \"<#80351110224678912>\" end").unwrap();
    assert_eq!(args.parse::<u8>().unwrap(), 5);

    let error = args.parse::<i32>().unwrap_err();
    assert_eq!(error.argument(), Some(2));
    assert_eq!(error.input(), Some("x"));
    assert_eq!(
        error.to_string(),
        "argument 2: expected an integer, got `x`"
    );
    assert_eq!(args.optional::<i32>().unwrap(), None);
    assert_eq!(args.string().unwrap(), "x");

    // Quoted mentions are still mentions: quotes only group words.
    let mentions: Vec<Mention> = args.greedy().unwrap();
    assert_eq!(mentions.len(), 2);
    assert_eq!(args.arguments_read(), 4);
    assert_eq!(args.greedy::<u64>().unwrap(), Vec::<u64>::new());
    assert_eq!(args.parse::<String>().unwrap(), "end");

    let error = args.parse::<UserId>().unwrap_err();
    assert_eq!(
        error.kind(),
        &ArgErrorKind::Missing {
            expected: "a user mention or ID"
        }
    );
    assert_eq!(error.argument(), Some(6));
    assert_eq!(args.optional::<UserId>().unwrap(), None);
}

#[test]
fn saved_emojis_read_back_the_same() {
    // Test IDs and unusual names are shorter or longer than what people
    // write, so reading saved text is less strict than `parse`.
    for text in ["🎉", "<:wave:42>", "<a:x:80351110224678912>"] {
        let json = serde_json::to_string(text).unwrap();
        let emoji: AnyEmoji = serde_json::from_str(&json).unwrap();
        assert_eq!(matches!(emoji, AnyEmoji::Custom(_)), text.starts_with('<'));
        assert_eq!(serde_json::to_string(&emoji).unwrap(), json);
    }
    let custom: CustomEmoji = serde_json::from_str(r#""<a:x:42>""#).unwrap();
    assert!(custom.animated());
    assert!(serde_json::from_str::<CustomEmoji>(r#""🎉""#).is_err());
}

#[test]
fn emojis_and_links_parse_from_text() {
    assert_eq!("🎉".parse(), Ok(AnyEmoji::Unicode("🎉".into())));
    let error = "party".parse::<AnyEmoji>().unwrap_err();
    assert_eq!(error.input(), Some("party"));
    let text = format!("<:wave:{ID}>");
    assert_eq!(text.parse::<CustomEmoji>().unwrap().id().get(), ID);
}

#[test]
fn rest_as_reads_everything_left() {
    let mut args = Args::new("timeout 2h  15m ").unwrap();
    args.string().unwrap();
    assert_eq!(
        args.rest_as::<Duration>().unwrap(),
        Duration::from_secs(8100)
    );
    assert!(args.is_empty());

    let mut args = Args::new("timeout soon").unwrap();
    args.string().unwrap();
    let error = args.rest_as::<Duration>().unwrap_err();
    assert_eq!(error.input(), Some("soon"));
    assert_eq!(error.argument(), Some(2));
    assert_eq!(args.rest(), "soon");
    assert!(matches!(
        args.rest_as::<String>().unwrap_err().kind(),
        ArgErrorKind::Missing { .. }
    ));
}

#[test]
fn times_and_colors() {
    let time = Timestamp::from_unix_millis(1_766_700_000_000).unwrap();
    for text in ["<t:1766700000>", "<t:1766700000:R>", "2025-12-25T22:00:00Z"] {
        assert_eq!(Timestamp::from_arg(text), Ok(time), "{text}");
    }
    for text in [
        "1766700000",
        "<t:1:x>",
        "<t:1:RR>",
        "<t:+1>",
        "<t:>",
        "<t:1:>",
        "tomorrow",
    ] {
        assert_eq!(
            Timestamp::from_arg(text),
            Err(invalid::<Timestamp>()),
            "{text}"
        );
    }
    let negative = Timestamp::from_arg("<t:-1>").unwrap();
    assert_eq!(negative.as_unix_millis(), -1000);
    assert_eq!(Color::from_arg("#fff"), Ok(Color::WHITE));
    assert_eq!(Color::from_arg("no"), Err(invalid::<Color>()));
}
