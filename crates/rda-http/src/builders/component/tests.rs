use super::*;
use crate::api::UpdateWebhookMessageRequest;
use crate::builders::Reply;

fn json(value: &impl serde_core::Serialize) -> String {
    serde_json::to_string(value).unwrap()
}

#[test]
fn buttons_share_a_row_of_five() {
    let button = |number: usize| Button::primary(number.to_string(), number.to_string());
    let rows = |reply: &Reply| -> Vec<usize> {
        let rows = serde_json::to_value(&reply.components).unwrap();
        let rows = rows.as_array().unwrap().iter();
        rows.map(|row| row["components"].as_array().unwrap().len())
            .collect()
    };
    let six = (0..6).fold(Reply::new(), |reply, n| reply.button(button(n)));
    assert_eq!(rows(&six), [5, 1]);
    let seven = Reply::new().button(button(9)).buttons((0..7).map(button));
    assert_eq!(rows(&seven), [1, 5, 2], "a row of their own");
    let menu = Select::string("menu").options([SelectOption::new("A", "a")]);
    let mixed = Reply::new().select(menu).button(button(1));
    assert_eq!(rows(&mixed), [1, 1], "a menu fills its row");
    assert!(validate(&mixed.components).is_ok());
    assert_eq!(rows(&Reply::new().buttons([])), [0; 0]);

    let card = Container::empty()
        .text("Hi")
        .button(button(1))
        .button(button(2));
    let card = serde_json::to_value(Component::from(card)).unwrap();
    assert_eq!(
        card["components"][1]["components"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn components_carry_their_number_once() {
    let numbered = Component::from(Separator::new().id(7));
    let json = serde_json::to_value(&numbered).unwrap();
    assert_eq!(json["id"], 7);
    let button = Component::row([Button::primary("Go", "go").id(8)]);
    assert_eq!(
        serde_json::to_value(&button).unwrap()["components"][0]["id"],
        8
    );
    assert!(validate(&[numbered.clone(), button]).is_ok());
    let text = Component::from(TextDisplay::new("Hi").id(9));
    assert_eq!(serde_json::to_value(&text).unwrap()["id"], 9);
    let row = Component::from(
        ActionRow::new([Button::primary("Go", "go")])
            .component(Button::danger("Stop", "stop"))
            .id(9),
    );
    let json = serde_json::to_value(&row).unwrap();
    assert_eq!(json["id"], 9);
    assert_eq!(json["components"].as_array().unwrap().len(), 2);
    assert!(validate(&[text, row]).is_err(), "both have the number 9");
    let error = validate(&[numbered.clone(), numbered]).unwrap_err();
    assert!(error.to_string().contains("same `id`"), "{error}");
}

#[test]
fn section_texts_and_menu_items_share_the_numbers_of_the_message() {
    let section = |first, second, accessory| {
        let texts = [
            TextDisplay::new("One").id(first),
            TextDisplay::new("Two").id(second),
        ];
        let button = Button::primary("Go", "go").id(accessory);
        validate(&[Section::new(texts, button).into()])
    };
    assert!(section(1, 2, 3).is_ok());
    assert!(section(0, 0, 0).is_ok(), "0 is the same as no number");
    let error = section(1, 1, 3).unwrap_err();
    assert_eq!(error.path, "components[0].components[1]");
    let error = section(1, 2, 2).unwrap_err();
    assert_eq!(error.path, "components[0].accessory");

    let menu = |id| {
        let items = [
            MenuItem::new("Kick", "kick").id(4),
            MenuItem::new("Ban", "ban").id(id),
        ];
        validate(&[Component::row([OverflowMenu::new(items)])])
    };
    assert!(menu(5).is_ok());
    let error = menu(4).unwrap_err();
    assert!(error.path.ends_with("groups[0].components[1]"), "{error}");
}

#[test]
fn flag_setters_with_a_condition_match_the_plain_ones() {
    assert_eq!(
        Button::primary("A", "a").disabled_if(true),
        Button::primary("A", "a").disabled()
    );
    assert_eq!(
        Button::primary("A", "a").disabled().disabled_if(false),
        Button::primary("A", "a")
    );
    assert_eq!(
        SelectOption::new("A", "a").selected_if(true),
        SelectOption::new("A", "a").selected()
    );
    assert_eq!(
        SelectOption::new("A", "a").selected().selected_if(false),
        SelectOption::new("A", "a")
    );
    assert_eq!(
        Select::users("u").disabled_if(true),
        Select::users("u").disabled()
    );
    assert_eq!(
        Select::users("u").disabled().disabled_if(false),
        Select::users("u")
    );
    assert_eq!(
        Separator::new().invisible_if(true).large_if(true),
        Separator::new().invisible().large()
    );
    assert_eq!(
        Separator::new()
            .invisible()
            .large()
            .invisible_if(false)
            .large_if(false),
        Separator::new()
    );
    let container = || Container::new([Component::text("a")]);
    assert_eq!(container().spoiler_if(true), container().spoiler());
    assert_eq!(container().spoiler().spoiler_if(false), container());
    let thumbnail = || Thumbnail::new("https://x.y/a.png");
    assert_eq!(thumbnail().spoiler_if(true), thumbnail().spoiler());
    assert_eq!(thumbnail().spoiler().spoiler_if(false), thumbnail());
    let item = || MediaItem::new("https://x.y/a.png");
    assert_eq!(item().spoiler_if(true), item().spoiler());
    assert_eq!(item().spoiler().spoiler_if(false), item());
    let file = || FileDisplay::new("log.txt");
    assert_eq!(file().spoiler_if(true), file().spoiler());
    assert_eq!(file().spoiler().spoiler_if(false), file());
    assert_eq!(
        json(&Component::from(file().spoiler_if(false))),
        json(&Component::from(file()))
    );
}

#[test]
fn components_serialize_with_their_types() {
    let row = Component::row([
        Button::primary("A", "a"),
        Button::link("Docs", "https://x.y"),
    ]);
    assert_eq!(
        json(&row),
        r#"{"type":1,"components":[{"type":2,"style":1,"label":"A","custom_id":"a"},{"type":2,"style":5,"label":"Docs","url":"https://x.y"}]}"#
    );
    let card = Container::new([
        Component::from(Section::new(
            ["**Title**"],
            Thumbnail::new("https://x.y/a.png"),
        )),
        Separator::new().into(),
        Component::text("body"),
    ])
    .accent_color(Color::BLURPLE);
    assert_eq!(
        json(&Component::from(card)),
        r#"{"type":17,"components":[{"type":9,"components":[{"type":10,"content":"**Title**"}],"accessory":{"type":11,"media":{"url":"https://x.y/a.png"}}},{"type":14,"divider":true,"spacing":1},{"type":10,"content":"body"}],"accent_color":5793266}"#
    );
}

#[test]
fn newer_components_serialize_and_validate() {
    let sku = SkuId::new(7).unwrap();
    let emoji = rda_model::id::EmojiId::new(9).unwrap();
    assert_eq!(
        json(&Component::from(Button::premium(sku))),
        r#"{"type":2,"style":6,"sku_id":"7"}"#
    );
    assert_eq!(
        json(&Component::from(
            Button::primary("Party", "p").emoji(ReactionEmoji::custom(emoji, "party").animated())
        )),
        r#"{"type":2,"style":1,"label":"Party","custom_id":"p","emoji":{"id":"9","name":"party","animated":true}}"#
    );
    assert_eq!(
        json(&Component::from(
            Button::link("Go", "https://x.y").emoji(emoji)
        )),
        r#"{"type":2,"style":5,"label":"Go","url":"https://x.y","emoji":{"id":"9","name":"_"}}"#
    );
    assert!(validate(&[Component::row([Button::premium(sku).emoji("x")])]).is_err());
    for wrong in [
        Button::primary("", "p"),
        Button::link("", "https://x.y"),
        Button::primary("Open", "p").style(ButtonStyleType::Link),
        Button::primary("Buy", "p").style(ButtonStyleType::Premium),
        Button::link("Go", "https://x.y").style(ButtonStyleType::Success),
    ] {
        assert!(
            validate(&[Component::row([wrong.clone()])]).is_err(),
            "{wrong:?}"
        );
    }
    let icon_only = Button::primary("", "p")
        .emoji("x")
        .style(ButtonStyleType::Danger);
    assert!(validate(&[Component::row([icon_only])]).is_ok());

    let gallery = MediaGallery::new([
        MediaItem::new("https://x.y/a.png").description("A cat"),
        MediaItem::new("attachment://b.png").spoiler(),
    ]);
    assert_eq!(
        json(&Component::from(gallery.clone())),
        r#"{"type":12,"items":[{"media":{"url":"https://x.y/a.png"},"description":"A cat"},{"media":{"url":"attachment://b.png"},"spoiler":true}]}"#
    );
    let mut issues = Vec::new();
    accessibility(&[gallery.into()], &mut issues);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].path, "components[0].items[1]");
    assert!(validate(&[MediaGallery::new([]).into()]).is_err());

    assert_eq!(
        json(&Component::from(FileDisplay::new("log.txt").spoiler())),
        r#"{"type":13,"file":{"url":"attachment://log.txt"},"spoiler":true}"#
    );
    assert!(Component::from(FileDisplay::new("x")).is_v2());
}

#[test]
fn select_defaults_fit_the_kind_and_range() {
    let user = UserId::new(1).unwrap();
    let role = RoleId::new(2).unwrap();
    let menu = Select::mentionables("who")
        .min(1)
        .max(2)
        .default_values([DefaultValue::User(user), DefaultValue::Role(role)]);
    assert_eq!(
        json(&Component::from(menu.clone())),
        r#"{"type":7,"custom_id":"who","min_values":1,"max_values":2,"default_values":[{"id":"1","type":"user"},{"id":"2","type":"role"}]}"#
    );
    assert!(validate(&[Component::row([menu])]).is_ok());

    let wrong = Select::new("r", SelectKind::Role).default_values([user]);
    assert_eq!(
        validate(&[Component::row([wrong])]).unwrap_err().path,
        "components[0].components[0].default_values[0]"
    );
    let too_many = Select::new("u", SelectKind::User).default_values([user, user]);
    assert!(validate(&[Component::row([too_many])]).is_err());

    let channels = Select::new("c", SelectKind::Channel).channel_types([ChannelType::GuildText]);
    assert!(json(&Component::from(channels)).contains(r#""channel_types":[0]"#));
}

#[test]
fn validation_catches_rules_before_sending() {
    let duplicate = [Component::row([
        Button::primary("1", "x"),
        Button::primary("2", "x"),
    ])];
    let error = validate(&duplicate).unwrap_err();
    assert_eq!(error.duplicate.as_deref(), Some("x"));
    assert_eq!(error.path, "components[0].components[1]");

    let six = Component::row((0..6).map(|i| Button::primary("b", format!("b{i}"))));
    assert_eq!(
        validate(&[six]).unwrap_err().what,
        "buttons in an action row"
    );

    let crowded = Component::row([
        Component::from(Select::string("s").option(SelectOption::new("a", "a"))),
        Button::primary("b", "b").into(),
    ]);
    assert!(validate(&[crowded]).is_err(), "a select sits alone");

    let many: Vec<_> = (0..41).map(|i| Component::text(format!("{i}"))).collect();
    assert_eq!(validate(&many).unwrap_err().what, "total components");

    let mixed = Reply::new().content("hi").component(Component::text("v2"));
    assert!(
        mixed.validate().is_err(),
        "content is not allowed in a V2 message"
    );
    assert!(
        Reply::new()
            .component(Component::text("v2"))
            .validate()
            .is_ok()
    );
}

#[test]
fn select_menus_keep_to_their_limits() {
    let check = |menu: Select| {
        validate(&[Component::row([menu])])
            .err()
            .map(|error| error.what)
    };
    let fruit = || Select::string("fruit").option(SelectOption::new("Apple", "apple"));
    assert_eq!(check(fruit()), None);
    assert_eq!(
        check(Select::string("none")),
        Some("select options (1 to 25)")
    );
    let many = (0..26).map(|i| SelectOption::new("o", format!("{i}")));
    assert_eq!(
        check(Select::string("many").options(many)),
        Some("select options (1 to 25)")
    );
    assert_eq!(
        check(fruit().placeholder("p".repeat(151))),
        Some("placeholder characters")
    );
    assert_eq!(check(fruit().placeholder("p".repeat(150))), None);
    let long = "x".repeat(101);
    assert_eq!(
        check(Select::string("s").option(SelectOption::new(long.as_str(), "v"))),
        Some("option label characters")
    );
    assert_eq!(
        check(Select::string("s").option(SelectOption::new("l", long.as_str()))),
        Some("option value characters")
    );
    assert_eq!(
        check(fruit().option(SelectOption::new("l", "w").description(long.as_str()))),
        Some("option description characters")
    );
    assert_eq!(
        check(Select::users("u").max(0)),
        Some("max_values (1 to 25)")
    );
    assert_eq!(
        check(Select::users("u").max(26)),
        Some("max_values (1 to 25)")
    );
    assert_eq!(
        check(Select::users("u").min(26).max(25)),
        Some("min_values (0 to 25)")
    );
    assert_eq!(
        check(Select::users("u").min(3).max(2)),
        Some("min_values (at most max_values, which defaults to 1)")
    );
    assert_eq!(
        check(Select::users("u").min(2)),
        Some("min_values (at most max_values, which defaults to 1)")
    );
    assert_eq!(check(Select::users("u").min(0).max(25)), None);
    assert_eq!(
        check(fruit().min(2).max(2)),
        Some("select options (at least min_values)")
    );
    let (one, two) = (UserId::new(1).unwrap(), UserId::new(2).unwrap());
    assert_eq!(
        check(Select::users("u").min(2).max(3).default_values([one])),
        Some("default values (at least min_values)")
    );
    assert_eq!(
        check(Select::users("u").min(2).max(3).default_values([one, two])),
        None
    );
    assert!(json(&Component::from(Select::users("u").optional())).contains(r#""required":false"#));
    assert!(!json(&Component::from(Select::users("u"))).contains("required"));
}

#[test]
fn components_sit_only_where_discord_takes_them() {
    let button = || Component::from(Button::primary("b", "b"));
    let menu = || Component::from(Select::users("u"));
    let row = || Component::row([Button::primary("r", "r")]);
    let at = |components: &[Component], v2| {
        validate_message(components, v2)
            .err()
            .map(|error| error.path)
    };

    // Legacy messages: action rows only, at most five.
    assert_eq!(at(&[button()], false).as_deref(), Some("components[0]"));
    assert_eq!(at(&[menu()], false).as_deref(), Some("components[0]"));
    let rows: Vec<_> = (0..6)
        .map(|i| Component::row([Button::primary("r", format!("r{i}"))]))
        .collect();
    assert_eq!(
        validate_message(&rows, false).unwrap_err().what,
        "action rows in a message without Components V2"
    );
    assert!(validate_message(&rows[..5], false).is_ok());
    assert!(
        validate_message(&rows, true).is_ok(),
        "V2 counts components"
    );
    assert!(validate(&[button()]).is_err(), "inferred: not V2");

    // V2 messages: no bare buttons, selects or thumbnails at the top.
    let thumbnail = || Component::from(Thumbnail::new("https://x.y/a.png"));
    for bare in [button(), menu(), thumbnail()] {
        assert!(validate_message(&[bare], true).is_err());
    }

    // Rows hold buttons or one select, never nothing or another row.
    assert!(at(&[Component::row(Vec::<Component>::new())], false).is_some());
    assert_eq!(
        at(&[Component::row([row()])], false).as_deref(),
        Some("components[0].components[0]")
    );
    assert!(at(&[Component::row([Component::text("t")])], true).is_some());

    // Accessories are buttons or thumbnails; no section in a section.
    let section = |accessory: Component| Component::from(Section::new(["t"], accessory));
    assert!(at(&[section(button())], true).is_none());
    assert!(at(&[section(thumbnail())], true).is_none());
    assert_eq!(
        at(&[section(section(button()))], true).as_deref(),
        Some("components[0].accessory")
    );
    assert!(at(&[section(row())], true).is_some());

    // Containers hold V2 content and rows, but no containers or bare
    // buttons.
    let inner = Component::from(Container::new([Component::text("t")]));
    assert_eq!(
        at(&[Container::new([inner]).into()], true).as_deref(),
        Some("components[0].components[0]")
    );
    assert!(at(&[Container::new([button()]).into()], true).is_some());
    assert!(
        at(
            &[Container::new([row(), Component::text("t")]).into()],
            true
        )
        .is_none()
    );

    // A reply that sets the flag itself is checked as V2.
    let flagged = rows.into_iter().fold(
        Reply::new().flags(rda_model::message::MessageFlags::IS_COMPONENTS_V2),
        Reply::component,
    );
    assert!(flagged.validate().is_ok());
}

#[test]
fn a_v2_reply_sets_its_flag_and_an_edit_to_v2_clears_the_old_fields() {
    let reply = Reply::new().component(Component::text("hello"));
    assert!(reply.is_v2());
    assert_eq!(
        json(&UpdateWebhookMessageRequest::from(reply)),
        r#"{"allowed_mentions":{"parse":[]},"components":[{"type":10,"content":"hello"}],"content":null,"embeds":null,"flags":32768,"poll":null}"#
    );
}

#[test]
fn alt_text_over_1024_characters_is_refused() {
    let long = "a".repeat(MAX_ALT_TEXT_CHARS + 1);
    let fits = "a".repeat(MAX_ALT_TEXT_CHARS);
    let thumbnail = |text: &str| {
        Component::from(Section::new(
            ["t"],
            Thumbnail::new("https://x.y/a.png").description(text),
        ))
    };
    let gallery = |text: &str| {
        Component::from(MediaGallery::new([
            MediaItem::new("https://x.y/a.png").description("A cat"),
            MediaItem::new("https://x.y/b.png").description(text),
        ]))
    };

    assert!(validate(&[thumbnail(&fits), gallery(&fits)]).is_ok());
    let error = validate(&[thumbnail(&long)]).unwrap_err();
    assert_eq!(error.path, "components[0].accessory.description");
    assert_eq!((error.limit, error.actual), (1024, 1025));
    let error = validate(&[gallery(&long)]).unwrap_err();
    assert_eq!(error.path, "components[0].items[1].description");
}

#[test]
fn a_section_needs_text_in_each_of_its_texts() {
    let section = |texts: [&str; 2]| {
        [Component::from(Section::new(
            texts.map(str::to_owned),
            Button::primary("Go", "go"),
        ))]
    };
    validate(&section(["One", "Two"])).unwrap();
    let error = validate(&section(["One", ""])).unwrap_err();
    assert!(error.to_string().contains("needs text"), "{error}");
}

#[test]
fn a_file_is_found_under_the_name_it_is_uploaded_with() {
    use crate::builders::upload::Upload;

    let name = "monthly report (1).txt";
    let upload = Upload::bytes(name, "data");
    let json = serde_json::to_value(Component::from(FileDisplay::new(name))).unwrap();
    assert_eq!(
        json["file"]["url"],
        format!("attachment://{}", upload.name())
    );
    let json = serde_json::to_value(Component::from(FileDisplay::new("attachment://a.txt")));
    assert_eq!(json.unwrap()["file"]["url"], "attachment://a.txt");
}

#[test]
fn disabling_covers_the_items_of_an_overflow_menu() {
    let menu = |edit: fn(MenuItem) -> MenuItem| {
        Component::row([OverflowMenu::new([
            edit(MenuItem::new("Edit", "edit")),
            MenuItem::link("Rules", "https://example.com"),
        ])])
    };
    assert_eq!(
        Reply::new()
            .component(menu(|item| item))
            .disable_components(),
        Reply::new().component(menu(MenuItem::disabled))
    );
}

#[test]
fn texts_of_a_section_and_menu_items_carry_their_ids() {
    use crate::builders::component::{MenuItem, OverflowMenu};

    let section = Component::from(
        Section::new(
            [TextDisplay::new("0 votes").id(10)],
            OverflowMenu::new([MenuItem::new("Close", "close").id(12)]),
        )
        .text("Vote now"),
    );
    let json = serde_json::to_value(&section).unwrap();
    assert_eq!(json["components"][0]["id"], 10);
    assert!(json["components"][1].get("id").is_none());
    assert_eq!(json["accessory"]["groups"][0]["components"][0]["id"], 12);
}

#[test]
fn page_buttons_lead_to_the_next_pages_and_stop_at_the_ends() {
    let json = |page, pages| {
        let row = Component::page_buttons(page, pages, |page| format!("top:{page}"));
        validate(std::slice::from_ref(&row)).unwrap();
        serde_json::to_value(row).unwrap()["components"].clone()
    };
    let middle = json(2, 10);
    assert_eq!(middle[0]["custom_id"], "top:1");
    assert_eq!(middle[0]["emoji"]["name"], "◀️");
    assert_eq!(middle[0].get("label"), None);
    assert_eq!(middle[1]["label"], "2 / 10");
    assert_eq!(middle[1]["disabled"], true);
    assert_eq!(middle[2]["custom_id"], "top:3");
    assert_eq!(middle[2].get("disabled"), None);
    let only = json(1, 1);
    assert_eq!(only[0]["disabled"], true);
    assert_eq!(only[2]["disabled"], true);
}

#[test]
fn one_button_of_a_reply_is_changed_wherever_it_is() {
    use crate::builders::Reply;

    let reply = |take: Button| {
        let row = Component::row([Button::secondary("Close", "close"), take]);
        Reply::new().component(Container::new([row]))
    };
    let taken = reply(Button::primary("Take", "take")).change_button("take", |button| {
        button
            .label("Taken")
            .style(ButtonStyleType::Success)
            .disabled()
    });
    assert_eq!(taken, reply(Button::success("Taken", "take").disabled()));
    let same = reply(Button::primary("Take", "take"));
    assert_eq!(
        same.clone().change_button("nothing", Button::disabled),
        same
    );
}
