use std::sync::Arc;

use rda_http::route::Method;
use rda_model::json::FromJson as _;
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

use super::*;

const SKUS: &str = "/applications/{application_id}/skus";
// discord: developers/resources/sku.mdx, "SKU Object" and "SKU Types"
// (2 durable, 3 consumable, 5 subscription, 6 the system-generated
// subscription group).
const LIST: &str = r#"[
    {"id": "1088510058284990888", "type": 5, "application_id": "788708323867885999",
     "name": "Premium", "slug": "premium", "flags": 128},
    {"id": "1088510053054906777", "type": 6, "application_id": "788708323867885999",
     "name": "Premium", "slug": "premium", "flags": 128},
    {"id": "1088510058284990999", "type": 3, "application_id": "788708323867885999",
     "name": "100 Coins", "slug": "100-coins", "flags": 4}
]"#;

fn skus() -> Vec<Sku> {
    Vec::<Sku>::from_json(&mut LIST.as_bytes().to_vec()).unwrap()
}

/// A fresh folder for one test.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rda-cli-skus-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs `work` with a buffer for each stream; returns the exit code,
/// stdout and stderr.
fn capture(work: impl FnOnce(&mut Streams<'_>) -> u8) -> (u8, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = work(&mut Streams {
        out: &mut out,
        err: &mut err,
    });
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn the_list_is_read_from_discord() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, SKUS, MockResponse::json(200, LIST));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let listed = runtime.block_on(async {
        let (http, _limiter) = Http::builder(Token::new("abc.def").unwrap())
            .transport(discord.transport())
            .build(
                &TokioRuntime::new(TaskTracker::new()),
                Arc::new(RealClock::new()),
            )
            .unwrap();
        list(&http, ApplicationId::new(1).unwrap()).await
    });
    assert_eq!(listed.unwrap().len(), 3);
    assert!(
        discord.calls_to(Method::Get, SKUS)[0]
            .path_and_query
            .ends_with("/applications/1/skus")
    );
}

#[test]
fn a_first_pull_writes_every_sku_but_the_group() {
    let path = folder("first").join("skus.lock");
    let (code, out, err) = capture(|streams| pull(&path, &[], &skus(), streams));
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("Wrote 2 SKU(s)"), "{out}");
    assert!(
        out.contains("+ PREMIUM  (SKU 1088510058284990888)"),
        "{out}"
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        text,
        format!(
            "{HEADER}PREMIUM = 1088510058284990888 subscription\n\
             SKU_100_COINS = 1088510058284990999 consumable\n"
        )
    );
    // The file is what `include_skus!` reads.
    assert_eq!(sku_lock::parse(&text).unwrap().len(), 2);

    let lock = read(&path).unwrap().unwrap();
    let (code, out, _) = capture(|streams| pull(&path, &lock, &skus(), streams));
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("is up to date"), "{out}");
}

#[test]
fn edited_names_are_kept_and_removed_skus_dropped() {
    let path = folder("merge").join("skus.lock");
    let old = sku_lock::parse(
        "PRO = 1088510058284990888 subscription\n\
         PREMIUM = 1088510058284990777 durable\n\
         GONE = 1088510058284990111 consumable\n",
    )
    .unwrap();
    let mut list = skus();
    // A new SKU whose name clashes with a kept one.
    list[1].name = "Pro".into();
    list[1].kind = SkuKind::Durable;
    let (code, out, err) = capture(|streams| pull(&path, &old, &list, streams));
    assert_eq!(code, EXIT_OK, "{err}");
    let lock = sku_lock::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let names: Vec<&str> = lock.iter().map(|sku| sku.name.as_str()).collect();
    assert_eq!(names, ["PRO_2", "PRO", "SKU_100_COINS"]);
    assert!(out.contains("- PREMIUM  (SKU 1088510058284990777"), "{out}");
    assert!(out.contains("- GONE"), "{out}");
    assert!(out.contains("+ PRO_2"), "{out}");
    assert!(!out.contains("+ PRO "), "kept names are not new: {out}");
}

#[test]
fn a_changed_kind_is_shown() {
    let path = folder("kind").join("skus.lock");
    let old = sku_lock::parse(
        "PREMIUM = 1088510058284990888 durable\n\
         SKU_100_COINS = 1088510058284990999 consumable\n",
    )
    .unwrap();
    let (code, out, _) = capture(|streams| pull(&path, &old, &skus(), streams));
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("~ PREMIUM  (now subscription)"), "{out}");
}

#[test]
fn check_fails_on_a_stale_or_missing_lock() {
    let path = PathBuf::from("skus.lock");
    let (code, _, err) = capture(|streams| check_lock(&path, None, &skus(), streams));
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("rda skus pull"), "{err}");

    let stale =
        sku_lock::parse("PRO = 1088510058284990888 subscription\nOLD = 5 durable\n").unwrap();
    let (code, out, err) = capture(|streams| check_lock(&path, Some(&stale), &skus(), streams));
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("`OLD` (SKU 5) no longer exists"), "{err}");
    assert!(out.contains("note: SKU 1088510058284990999"), "{out}");
    assert!(!out.contains("1088510053054906777"), "no group: {out}");

    let current = sku_lock::parse(
        "PRO = 1088510058284990888 subscription\n\
         COINS = 1088510058284990999 consumable\n",
    )
    .unwrap();
    let (code, out, _) = capture(|streams| check_lock(&path, Some(&current), &skus(), streams));
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("matches"), "{out}");
}

#[test]
fn a_malformed_file_is_refused_before_any_request() {
    let path = folder("malformed").join("skus.lock");
    std::fs::write(&path, "pro = 1 durable\n").unwrap();
    let error = read(&path).unwrap_err();
    assert!(error.contains("line 1"), "{error}");
    assert!(error.contains("fix or delete"), "{error}");
    assert_eq!(read(&path.with_file_name("none.lock")).unwrap(), None);
}
