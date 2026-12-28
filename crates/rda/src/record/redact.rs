//! The redactor every recorded payload passes through before it is
//! written: [`Redactor`].

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};

use serde_json::{Map, Value};

/// The text that replaces a secret or a personal detail.
pub const REDACTED: &str = "redacted";

/// The bits of a snowflake below its millisecond timestamp.
const LOW_BITS: u64 = (1 << 22) - 1;

/// Removes secrets and personal data from JSON payloads, the same way for
/// the whole of one recording.
///
/// What it changes, in every object at any depth:
///
/// - **Secrets**: the value of every key named `token`, ending in
///   `_token` or containing `secret` becomes `"redacted"` (in a list or an
///   object under it, every string does), and so does any word in any string that looks like a bot token (three dot
///   separated base64url parts).
/// - **IDs**: every snowflake (a string of 17 to 20 digits, as a value,
///   an array element or an object key) is remapped with a keyed hash:
///   the same ID maps to the same new ID throughout the recording, the
///   key is random and never stored, so the mapping cannot be reversed
///   from the file. The millisecond timestamp of the snowflake is kept,
///   so creation times, message age rules and clock skew estimates
///   behave as they did; only the lower 22 bits change. Values under
///   permission and flag keys (`permissions`, `allow`, `deny`, `flags`,
///   `*_flags`) are bit sets, not IDs, and stay.
/// - **User names**: `username`, `global_name` and `nick` become
///   `user_<n>`, numbered in order of appearance, the same name always
///   getting the same number.
/// - **Content** (unless the recording keeps it): `content`, and the
///   `title`, `description`, `name`, `value` and `text` strings inside
///   `embeds`, become a placeholder of the same length that keeps the
///   Markdown structure: letters become `x`, digits `0`, everything else
///   (spaces, punctuation, Markdown symbols, emoji) stays. Likewise
///   attachment file names and descriptions, what is typed into the text
///   inputs of a modal, the question and the answers of a poll, a `reason`
///   (as in the audit log), the `matched_content` of AutoMod, and the
///   `state` and `details` of an activity.
/// - **Contact details**: `email` and `phone` values, and words in any
///   string that look like an email address, an IPv4 address or an
///   international phone number (`+` and at least 7 digits), become
///   `"redacted"`.
/// - **CDN links**: the signature query (`ex`, `is`, `hm`) is stripped
///   from `cdn.discordapp.com` and `media.discordapp.net` links.
///
/// What it does not change: custom IDs (they may be signed, and changing
/// them would break the replay), option values other than IDs, and guild,
/// channel and role names. Treat a recording as personal data even so.
pub struct Redactor {
    hasher: RandomState,
    names: HashMap<String, usize>,
    keep_content: bool,
    remap: bool,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The hash key and the name table are what make the redaction
        // irreversible; neither is shown.
        f.debug_struct("Redactor")
            .field("keep_content", &self.keep_content)
            .finish_non_exhaustive()
    }
}

impl Redactor {
    /// A redactor with a fresh random key. With `keep_content`, content
    /// (see the [type's docs](Self)) is kept as it is; everything else is
    /// still redacted.
    pub fn new(keep_content: bool) -> Self {
        Self {
            hasher: RandomState::new(),
            names: HashMap::new(),
            keep_content,
            remap: true,
        }
    }

    /// A redactor that applies only the rules that do not depend on the
    /// recording (secrets, content placeholders unless `keep_content`,
    /// contact details, CDN signatures) and leaves IDs and user names
    /// alone.
    ///
    /// Applying it to a payload redacted with the same `keep_content`
    /// changes nothing, so a replay uses it to compare the requests a bot
    /// makes now with the redacted requests in a recording. Without
    /// `keep_content`, texts compare by their placeholders: a change of
    /// wording that keeps the length and the punctuation does not show.
    pub fn stable(keep_content: bool) -> Self {
        Self {
            remap: false,
            ..Self::new(keep_content)
        }
    }

    /// Redacts `value` in place.
    pub fn redact(&mut self, value: &mut Value) {
        self.walk(value, Context::None);
    }

    /// Remaps a snowflake given as a string, or returns `None` when
    /// `text` is not one (or this redactor does not remap IDs).
    pub fn remap_id(&self, text: &str) -> Option<String> {
        if !self.remap || !is_snowflake(text) {
            return None;
        }
        let id: u64 = text.parse().ok()?;
        let low = self.hasher.hash_one(id) & LOW_BITS;
        Some(((id & !LOW_BITS) | low).to_string())
    }

    fn walk(&mut self, value: &mut Value, context: Context<'_>) {
        match value {
            Value::Object(map) => self.object(map, context),
            Value::Array(items) => {
                for item in items {
                    self.walk(item, context);
                }
            }
            Value::String(text) => {
                if let Some(new) = self.string(text, context) {
                    *text = new;
                }
            }
            _ => {}
        }
    }

    fn object(&mut self, map: &mut Map<String, Value>, context: Context<'_>) {
        let in_secret = matches!(context, Context::Secret);
        let in_embed = matches!(context, Context::Key("embeds"));
        let in_attachment = matches!(context, Context::Key("attachments"));
        let in_activity = matches!(context, Context::Key("activities"));
        // discord: developers/resources/poll.mdx, "Poll Media Object".
        let in_poll = matches!(context, Context::Key("question" | "poll_media"));
        // discord: developers/components/reference.mdx, "Text Input": type 4.
        // An option of a command has a type too, but no custom ID.
        let is_text_input =
            map.get("type").and_then(Value::as_u64) == Some(4) && map.contains_key("custom_id");
        let entries = std::mem::take(map);
        for (key, mut value) in entries {
            let key = self.remap_id(&key).unwrap_or(key);
            // discord: developers/events/gateway-events.mdx, "Activity
            // Secrets": an object whose own keys do not say what they hold.
            let context = if in_secret || is_secret_key(&key) {
                Context::Secret
            } else if in_embed && EMBED_TEXT.contains(&key.as_str())
                || in_attachment && matches!(key.as_str(), "filename" | "description")
                || in_activity && matches!(key.as_str(), "state" | "details")
                || in_poll && key == "text"
                || is_text_input && key == "value"
            {
                Context::Content
            } else if in_embed {
                // Footers, authors and fields are embed objects too.
                Context::Key("embeds")
            } else {
                Context::Key(&key)
            };
            self.walk(&mut value, context);
            map.insert(key, value);
        }
    }

    /// The replacement for the string `text` found under `context`, if it
    /// changes.
    fn string(&mut self, text: &str, context: Context<'_>) -> Option<String> {
        let key = match context {
            Context::Secret => return (text != REDACTED).then(|| REDACTED.to_owned()),
            Context::Content => return self.content(text),
            Context::Key(key) => key,
            Context::None => "",
        };
        if matches!(key, "email" | "phone") {
            return (text != REDACTED).then(|| REDACTED.to_owned());
        }
        if is_bit_set_key(key) {
            return None;
        }
        if let Some(id) = self.remap_id(text) {
            return Some(id);
        }
        match key {
            "username" | "global_name" | "nick" if self.remap => {
                let next = self.names.len() + 1;
                let number = *self.names.entry(text.to_owned()).or_insert(next);
                Some(format!("user_{number}"))
            }
            // discord: developers/events/gateway-events.mdx, "Auto Moderation
            // Action Execution"; developers/resources/audit-log.mdx, "Audit
            // Log Entry Object".
            "content" | "matched_content" | "reason" => self.content(text),
            _ => scrub(text),
        }
    }

    /// The replacement for `value`, percent-decoded, of the parameter `name`
    /// of a query, if it changes.
    // discord: developers/resources/message.mdx, "Search Guild Messages"
    // (`content`), and developers/resources/guild.mdx, "Search Guild
    // Members" (`query`): what somebody searched for.
    pub(super) fn query_value(&self, name: &str, value: &str) -> Option<String> {
        if is_secret_key(name) || name.contains("token") || name == "code" {
            return Some(REDACTED.to_owned());
        }
        if let Some(id) = self.remap_id(value) {
            return Some(id);
        }
        if matches!(name, "content" | "query") {
            return self.content(value);
        }
        scrub(value)
    }

    fn content(&self, text: &str) -> Option<String> {
        if self.keep_content {
            return scrub(text);
        }
        // Scrubbed first, so a token in a message does not even leave its
        // length behind.
        let scrubbed = scrub(text);
        let placeholder = placeholder(scrubbed.as_deref().unwrap_or(text));
        (placeholder != text).then_some(placeholder)
    }
}

/// Where a string was found.
#[derive(Clone, Copy)]
enum Context<'a> {
    /// At the top level.
    None,
    /// Under this object key.
    Key(&'a str),
    /// A content string, replaced unless content is kept.
    Content,
    /// Under a key that holds a secret, at any depth.
    Secret,
}

/// The text keys of embeds and their parts.
const EMBED_TEXT: [&str; 5] = ["title", "description", "name", "value", "text"];

fn is_secret_key(key: &str) -> bool {
    key == "token" || key.ends_with("_token") || key.contains("secret")
}

fn is_bit_set_key(key: &str) -> bool {
    key.contains("permissions")
        || matches!(key, "allow" | "deny" | "flags")
        || key.ends_with("_flags")
}

/// Whether `text` looks like a Discord snowflake.
fn is_snowflake(text: &str) -> bool {
    (17..=20).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// `text` with letters replaced by `x` and digits by `0`.
fn placeholder(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_alphabetic() {
                'x'
            } else if c.is_numeric() {
                '0'
            } else {
                c
            }
        })
        .collect()
}

/// `text` with secret-looking and contact-looking words replaced and CDN
/// signatures stripped, or `None` when nothing changes.
fn scrub(text: &str) -> Option<String> {
    if let Some(url) = strip_cdn_signature(text) {
        return Some(url);
    }
    let mut changed = false;
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let start = rest.find(|c: char| !is_separator(c)).unwrap_or(rest.len());
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = rest.find(is_separator).unwrap_or(rest.len());
        let word = &rest[..end];
        if is_token(word) || is_email(word) || is_ipv4(word) || is_phone(word) {
            out.push_str(REDACTED);
            changed = true;
        } else if let Some(rest) = strip_named_token(word) {
            out.push_str(&rest);
            changed = true;
        } else if let Some(url) = strip_webhook_token(word) {
            out.push_str(&url);
            changed = true;
        } else {
            out.push_str(word);
        }
        rest = &rest[end..];
    }
    changed.then_some(out)
}

/// `word` with the bot tokens after a `=`, `:` or `/` replaced, as in
/// `TOKEN=..`; `None` when it holds none. These characters do not separate
/// words, since links and addresses with a port have them too.
fn strip_named_token(word: &str) -> Option<String> {
    let mut changed = false;
    let marks = ['=', ':', '/', '&', '?', '#', '@'];
    let mut out = String::with_capacity(word.len());
    for part in word.split_inclusive(marks) {
        // The mark, one byte long, ends its part.
        let inner = part.strip_suffix(marks).unwrap_or(part);
        let mark = &part[inner.len()..];
        if is_token(inner) {
            out.push_str(REDACTED);
            changed = true;
        } else {
            out.push_str(inner);
        }
        out.push_str(mark);
    }
    changed.then_some(out)
}

/// `word` with the token of a webhook URL (`.../webhooks/{id}/{token}`)
/// replaced; `None` when it holds no webhook token. A webhook object's
/// `url` carries the token, which lets anyone post through the webhook.
fn strip_webhook_token(word: &str) -> Option<String> {
    let marker = "/webhooks/";
    let at = word.find(marker)? + marker.len();
    let rest = &word[at..];
    let id_end = rest.find('/')?;
    if id_end == 0 || !rest[..id_end].bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let token_start = at + id_end + 1;
    let token_len = word[token_start..]
        .find(['/', '?', '#'])
        .unwrap_or(word.len() - token_start);
    if token_len == 0 {
        return None;
    }
    Some(format!(
        "{}{REDACTED}{}",
        &word[..token_start],
        &word[token_start + token_len..]
    ))
}

fn is_separator(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\''
                | '<'
                | '>'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | ','
                | ';'
                | '`'
                | '|'
                | '*'
        )
}

fn is_base64url(part: &str) -> bool {
    part.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn is_token(word: &str) -> bool {
    let parts: Vec<&str> = word.split('.').collect();
    // discord: discord-api-docs developers/reference.mdx ("Authentication"):
    // the example bot token is three dot separated base64url parts of 24, 6
    // and 27 characters; the bounds leave room for longer IDs and parts.
    parts.len() == 3
        && parts[0].len() >= 18
        && parts[1].len() >= 5
        && parts[2].len() >= 20
        && parts.iter().all(|part| is_base64url(part))
}

fn is_email(word: &str) -> bool {
    let Some((local, domain)) = word.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !local.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

fn is_ipv4(word: &str) -> bool {
    let word = word.split_once(':').map_or(word, |(host, _)| host);
    let parts: Vec<&str> = word.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.len() <= 3 && part.parse::<u8>().is_ok())
}

fn is_phone(word: &str) -> bool {
    let Some(number) = word.strip_prefix('+') else {
        return false;
    };
    let digits = number.bytes().filter(u8::is_ascii_digit).count();
    digits >= 7
        && number
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'-')
}

/// The CDN link `text` without its signature query, or `None` when `text`
/// is not a signed CDN link.
fn strip_cdn_signature(text: &str) -> Option<String> {
    // discord: discord-api-docs developers/reference.mdx ("Signed
    // Attachment CDN URLs"): the `ex`, `is` and `hm` parameters sign
    // attachment links; the example ends with an empty parameter.
    let is_cdn = [
        "https://cdn.discordapp.com/",
        "https://media.discordapp.net/",
    ]
    .iter()
    .any(|host| text.starts_with(host));
    let (base, query) = text.split_once('?')?;
    if !is_cdn {
        return None;
    }
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let name = pair.split_once('=').map_or(*pair, |(name, _)| name);
            !pair.is_empty() && !matches!(name, "ex" | "is" | "hm")
        })
        .collect();
    let url = if kept.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
    (url != text).then_some(url)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn redacted(mut value: Value) -> Value {
        Redactor::new(false).redact(&mut value);
        value
    }

    #[test]
    fn secrets_are_removed_everywhere() {
        let token = "MTA0MzQ1Njc4OTAxMjM0NTY3OA.GaBcDe.abcdefghijklmnopqrstuvwxyz0123";
        let value = redacted(json!({
            "token": "interaction-token",
            "d": {"access_token": "a", "client_secret": "b", "topic": format!("mine: {token}")},
        }));
        assert_eq!(value["token"], REDACTED);
        assert_eq!(value["d"]["access_token"], REDACTED);
        assert_eq!(value["d"]["client_secret"], REDACTED);
        assert_eq!(value["d"]["topic"], "mine: redacted");
        assert!(!value.to_string().contains("GaBcDe"));
    }

    #[test]
    fn everything_in_an_object_of_secrets_goes() {
        let value = redacted(json!({"activities": [{"name": "Chess", "secrets":
            {"join": "join-me", "spectate": "watch-me", "match": "me"}}], "client_secret": null}));
        // Still an object, so a replay can read the event.
        let secrets = json!({"join": REDACTED, "spectate": REDACTED, "match": REDACTED});
        assert_eq!(value["activities"][0]["secrets"], secrets);
        assert_eq!(value["client_secret"], Value::Null);
    }

    #[test]
    fn what_somebody_searched_for_is_content() {
        let of = |name, value| Redactor::new(false).query_value(name, value);
        assert_eq!(of("content", "bad word 1").as_deref(), Some("xxx xxxx 0"));
        assert_eq!(of("query", "mia").as_deref(), Some("xxx"));
        assert_eq!(of("code", "abc").as_deref(), Some(REDACTED));
        assert_eq!(of("wait", "true"), None);
        assert_eq!(of("author", "a@b.example").as_deref(), Some(REDACTED));
        let kept = Redactor::new(true).query_value("query", "mia");
        assert_eq!(kept, None);
    }

    #[test]
    fn a_token_is_found_next_to_what_people_write_around_it() {
        let token = "MTA0MzQ1Njc4OTAxMjM0NTY3OA.GaBcDe.abcdefghijklmnopqrstuvwxyz0123";
        for around in [
            "DISCORD_TOKEN={}",
            "token:{}",
            "**{}**",
            "||{}||",
            "[{}]",
            "{{}}",
            "?t={}&a=1",
            "Bot {}",
        ] {
            let text = around.replacen("{}", token, 1);
            let value = redacted(json!({"options": [{"value": text}]}));
            let value = value["options"][0]["value"].as_str().unwrap().to_owned();
            assert_eq!(value, around.replacen("{}", REDACTED, 1));
        }
        assert_eq!(strip_named_token("https://example.com/a?b=c"), None);
    }

    #[test]
    fn webhook_urls_lose_their_token() {
        let value = redacted(json!({
            "webhook": {"url": "https://discord.com/api/webhooks/123/abc-DEF_token?wait=true"},
        }));
        let url = value["webhook"]["url"].as_str().unwrap();
        assert!(!url.contains("abc-DEF_token"), "{url}");
        assert!(url.ends_with("/redacted?wait=true"), "{url}");
        assert_eq!(
            strip_webhook_token("https://discord.com/api/webhooks/123"),
            None
        );
    }

    #[test]
    fn ids_are_remapped_consistently_and_keep_their_timestamp() {
        let id = "1043456789012345678";
        let value = redacted(json!({
            "id": id,
            "author": {"id": id},
            "mention_roles": [id],
            "resolved": {"users": {id: {"id": id}}},
            "permissions": "1043456789012345678",
        }));
        let new = value["id"].as_str().unwrap().to_owned();
        assert_ne!(new, id);
        assert_eq!(value["author"]["id"], new.as_str());
        assert_eq!(value["mention_roles"][0], new.as_str());
        assert_eq!(value["resolved"]["users"][&new]["id"], new.as_str());
        assert_eq!(value["permissions"], id, "a bit set is not an ID");
        let (old, new): (u64, u64) = (id.parse().unwrap(), new.parse().unwrap());
        assert_eq!(old >> 22, new >> 22, "the timestamp stays");
    }

    #[test]
    fn two_recordings_map_ids_differently() {
        let one = redacted(json!({"id": "1043456789012345678"}));
        let two = redacted(json!({"id": "1043456789012345678"}));
        // 1 in 4 million to collide by chance.
        assert_ne!(one, two);
    }

    #[test]
    fn names_are_numbered_and_content_keeps_its_shape() {
        let value = redacted(json!({
            "author": {"username": "alice", "global_name": "Alice"},
            "member": {"nick": "alice"},
            "content": "**Hello** <@1043456789012345678>, see `code` 42!",
            "embeds": [{"title": "Über", "fields": [{"name": "a", "value": "b c"}], "url": "https://example.com"}],
        }));
        // Keys are visited in sorted order: `global_name` first.
        assert_eq!(value["author"]["global_name"], "user_1");
        assert_eq!(value["author"]["username"], "user_2");
        assert_eq!(
            value["member"]["nick"], "user_2",
            "the same name, the same number"
        );
        assert_eq!(
            value["content"],
            "**xxxxx** <@0000000000000000000>, xxx `xxxx` 00!"
        );
        assert_eq!(value["embeds"][0]["title"], "xxxx");
        assert_eq!(value["embeds"][0]["fields"][0]["value"], "x x");
        assert_eq!(value["embeds"][0]["url"], "https://example.com");
    }

    #[test]
    fn what_users_write_elsewhere_is_content_too() {
        let original = json!({
            "form": {"components": [{"type": 18, "component": {
                "type": 4, "custom_id": "text", "value": "my secret report",
            }}]},
            "message": {"poll": {
                "question": {"text": "Who comes?"},
                "answers": [{"answer_id": 1, "poll_media": {"text": "Only me"}}],
            }},
            "log": {"action_type": 22, "reason": "said bad words"},
            "rule": {"matched_content": "bad", "matched_keyword": "ba*"},
            "presence": {"status": "online", "activities": [
                {"name": "Custom Status", "type": 4, "state": "on holiday", "details": "by the sea"},
            ]},
            // An option of a command: a replay needs its value.
            "command": {"options": [{"type": 3, "name": "city", "value": "Bonn"}]},
        });
        let value = redacted(original.clone());
        let input = &value["form"]["components"][0]["component"];
        assert_eq!(input["value"], "xx xxxxxx xxxxxx");
        assert_eq!(input["custom_id"], "text");
        let poll = &value["message"]["poll"];
        assert_eq!(poll["question"]["text"], "xxx xxxxx?");
        assert_eq!(poll["answers"][0]["poll_media"]["text"], "xxxx xx");
        assert_eq!(value["log"]["reason"], "xxxx xxx xxxxx");
        assert_eq!(value["rule"]["matched_content"], "xxx");
        let activity = &value["presence"]["activities"][0];
        assert_eq!(activity["state"], "xx xxxxxxx");
        assert_eq!(activity["details"], "xx xxx xxx");
        assert_eq!(value["presence"]["status"], "online");
        assert_eq!(value["command"], original["command"]);
        let mut twice = value.clone();
        Redactor::stable(false).redact(&mut twice);
        assert_eq!(twice, value);

        let mut kept = original.clone();
        Redactor::new(true).redact(&mut kept);
        assert_eq!(kept, original);
    }

    #[test]
    fn content_is_kept_on_request_but_still_scrubbed() {
        let mut value = json!({"content": "ping me at someone@example.com or +49 30 1234567"});
        Redactor::new(true).redact(&mut value);
        assert_eq!(value["content"], "ping me at redacted or +49 30 1234567");
        let mut value = json!({"content": "call +4930123456"});
        Redactor::new(true).redact(&mut value);
        assert_eq!(value["content"], "call redacted");
    }

    #[test]
    fn contact_details_and_cdn_signatures_are_removed() {
        let value = redacted(json!({
            "email": "someone@example.com",
            "topic": "from 192.168.1.20:8080 today",
            "url": "https://cdn.discordapp.com/attachments/1/2/a.png?ex=1&is=2&hm=3&size=64",
            "proxy_url": "https://media.discordapp.net/attachments/1/2/a.png?ex=65d903de&is=65c68ede&hm=24&",
            "other": "https://example.com/?ex=1",
        }));
        assert_eq!(value["email"], REDACTED);
        assert_eq!(value["topic"], "from redacted today");
        assert_eq!(
            value["url"],
            "https://cdn.discordapp.com/attachments/1/2/a.png?size=64"
        );
        assert_eq!(value["other"], "https://example.com/?ex=1");
        assert_eq!(
            value["proxy_url"],
            "https://media.discordapp.net/attachments/1/2/a.png"
        );
    }

    #[test]
    fn the_stable_redactor_changes_nothing_twice() {
        let original = json!({
            "id": "1043456789012345678",
            "content": "Pong! 12",
            "author": {"username": "user_3"},
            "token": "abc",
        });
        let mut once = original.clone();
        Redactor::stable(false).redact(&mut once);
        assert_eq!(once["id"], "1043456789012345678");
        assert_eq!(once["content"], "xxxx! 00");
        assert_eq!(once["author"]["username"], "user_3");
        let mut twice = once.clone();
        Redactor::stable(false).redact(&mut twice);
        assert_eq!(once, twice);
    }
}
