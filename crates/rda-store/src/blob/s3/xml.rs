//! Reading the little XML that S3 answers with.
//!
//! The answers have no attributes, comments or repeated names on the way to
//! what is read here, so looking for the tags is enough.

use std::borrow::Cow;

/// The text between the first `<tag>` and the `</tag>` after it, as written.
pub(super) fn element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    elements(xml, tag).next()
}

/// The contents of every `<tag>`, in order.
pub(super) fn elements<'a>(xml: &'a str, tag: &str) -> impl Iterator<Item = &'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut rest = xml;
    std::iter::from_fn(move || {
        let start = rest.find(&open)? + open.len();
        let length = rest[start..].find(&close)?;
        let inside = &rest[start..start + length];
        rest = &rest[start + length + close.len()..];
        Some(inside)
    })
}

/// `text` with the entities of XML replaced by what they stand for.
pub(super) fn unescape(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let read = rest
            .find(';')
            .and_then(|end| Some((entity(&rest[1..end])?, end + 1)));
        let (char, length) = read.unwrap_or(('&', 1));
        out.push(char);
        rest = &rest[length..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16),
                None => number.parse(),
            };
            char::from_u32(code.ok()?)?
        }
    })
}

/// `text` as the contents of an element.
pub(super) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_are_found_in_order() {
        let xml = "<A><Key>1</Key></A><KeyCount>2</KeyCount><A><Key>3</Key></A><A><Key>";
        let keys = elements(xml, "A").filter_map(|a| element(a, "Key"));
        assert_eq!(keys.collect::<Vec<_>>(), ["1", "3"]);
        assert_eq!(element(xml, "Size"), None);
    }

    #[test]
    fn entities_come_back_as_they_were() {
        let text = "a & b <c> \"d\" 'e' &amp; \u{e9}";
        assert_eq!(unescape(&escape(text)), text);
        assert_eq!(unescape("&#39;&#x1F600;&apos;"), "'\u{1f600}'");
        assert_eq!(unescape("a & b &; &no; &#xZ;"), "a & b &; &no; &#xZ;");
    }
}
