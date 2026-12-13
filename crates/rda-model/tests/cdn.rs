//! The CDN convenience methods on model types, on payloads in the shapes
//! Discord's docs show.

use rda_base::time::Wall;
use rda_model::message::Attachment;

fn parse<T: serde_core::de::DeserializeOwned>(json: &str) -> T {
    serde_json::from_str(json).unwrap_or_else(|e| panic!("{e}: {json}"))
}

#[test]
fn attachment_signed_url() {
    // discord: developers/reference.mdx, "Example Attachment CDN URL"
    let attachment: Attachment = parse(
        r#"{"id": "1234567891233211234", "filename": "my_image.png", "size": 1024,
            "url": "https://cdn.discordapp.com/attachments/1012345678900020080/1234567891233211234/my_image.png?ex=65d903de&is=65c68ede&hm=2481f30d&",
            "proxy_url": "https://media.discordapp.net/attachments/1012345678900020080/1234567891233211234/my_image.png"}"#,
    );
    let signed = attachment.signed_url().unwrap();
    assert_eq!(
        signed.expires_at(),
        Wall::from_unix_millis(0x65d9_03de * 1000)
    );
    assert!(signed.is_expired(Wall::from_unix_millis(0x65d9_03de * 1000)));
    assert!(!signed.is_expired(Wall::from_unix_millis(0x65c6_8ede * 1000)));
}
