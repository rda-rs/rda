//! Damaged and made-up user text: no parser may panic, hang or let through
//! what it must not. `RDA_HOSTILE_ROUNDS` runs more than the usual rounds.

mod hostile;

const PIECES: &[&str] = &[
    "<@81384788765712384>",
    "<@!5>",
    "<#1>",
    "<@&2>",
    "<a:wave:81384788765712384>",
    "<:x:1>",
    "https://discord.com/channels/81384788765712384/381887113391505410/381887113391505411",
    "https://ptb.discord.com/channels/@me/3/4",
    "https://discord.gg/abc-DEF",
    "discord.com/invite/x",
    "\"two words\"",
    "\u{201c}curly\u{201d}",
    "'one",
    "\\\"",
    "```rs\nfn main() {}\n```",
    "``",
    "--key=value",
    "key:\"a b\"",
    "1h30m",
    "99999999999999999999d",
    "-9223372036854775809",
    "1e999",
    "NaN",
    "2026-02-29T24:61:61.999999+99:99",
    "2024-02-29T23:59:59.123456+00:00",
    "@everyone",
    "@here",
    "**bold** __u__ ~~s~~ ||x|| `c` > q\n# h\n-# s",
    "[a](https://example.com)",
    "Über",
    "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
    "\u{202e}rtl",
    "\u{200b}",
    " ",
    "\n",
    "\t",
    "!",
    "a_really_long_word_without_any_space_in_it",
];

const TELLING: &[char] = &[
    '<', '>', '@', '#', '&', ':', '\\', '"', '\'', '`', '*', '_', '|', '~', '-', '=', ' ', '\n',
    '0',
];

#[test]
fn damaged_text_is_read_without_trouble() {
    let rounds = std::env::var("RDA_HOSTILE_ROUNDS").ok();
    let rounds = rounds
        .and_then(|rounds| rounds.parse().ok())
        .unwrap_or(20_000);
    let mut random = fastrand::Rng::with_seed(13);
    for _ in 0..rounds {
        let mut text = String::new();
        for _ in 0..random.usize(1..8) {
            text.push_str(random.choice(PIECES).unwrap());
            if random.bool() {
                text.push(' ');
            }
        }
        for _ in 0..random.usize(..4) {
            let mut characters: Vec<char> = text.chars().collect();
            let at = random
                .usize(..characters.len().max(1))
                .min(characters.len());
            match random.u8(..3) {
                0 if at < characters.len() => drop(characters.remove(at)),
                1 => characters.insert(at, random.char(..)),
                _ => characters.insert(at, random.choice(TELLING).unwrap().to_owned()),
            }
            text = characters.into_iter().collect();
        }
        let mut data: Vec<u8> = std::iter::repeat_with(|| random.u8(..0x7F))
            .take(4)
            .collect();
        data.extend_from_slice(text.as_bytes());
        hostile::check(&data);
    }
}
