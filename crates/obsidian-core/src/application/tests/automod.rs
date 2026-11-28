//! AutoMod in a Discord server's settings.

use serde_json::json;

use super::*;
use crate::chat::{AutoModAction, AutoModRule, ServerSettingsPage, SettingsSection};
use obsidian_discord::ready::permission;

const SERVER: &str = "discord:10";

fn open() -> Application {
    let mut app = discord_server();
    change_server(&mut app, |server| {
        server.put_role(&json!({"id": "20", "name": "Mods", "position": 2,
                                "permissions": permission::MANAGE_GUILD.to_string()}));
    });
    app.dispatch(Action::OpenServerSettings(SERVER.into()));
    app.dispatch(Action::ServerSettingsSection(SettingsSection::AutoMod));
    app.apply(Event::ServerSettingsLoaded {
        server: SERVER.into(),
        section: SettingsSection::AutoMod,
        result: Ok(ServerSettingsPage::AutoMod(vec![])),
    });
    app
}

fn page(app: &Application) -> &AutoModPage {
    match &app.state.server_settings.as_ref().unwrap().page {
        Some(SettingsPage::AutoMod(page)) => page,
        _ => panic!("AutoMod isn't open"),
    }
}

fn asked(effects: &[Effect]) -> Option<&AutoModAction> {
    match effects {
        [Effect::Backend(Command::Discord(DiscordCommand::AutoMod { server, action }))]
            if server == SERVER =>
        {
            Some(action.as_ref())
        }
        _ => None,
    }
}

#[test]
fn automod_sets_up_rules_and_turns_them_off() {
    let mut app = open();
    assert!(
        app.settings_sections(SERVER)
            .contains(&SettingsSection::AutoMod)
    );
    // Suspected spam has nothing to fill in, so it goes at once.
    let effects = app.dispatch(Action::AutoMod(AutoModInput::SetUp(3)));
    assert!(matches!(
        asked(&effects),
        Some(AutoModAction::Create { trigger: 3, .. })
    ));
    let spam = AutoModRule {
        id: "1".into(),
        name: "Block Suspected Spam Content".into(),
        trigger: 3,
        enabled: true,
        ..Default::default()
    };
    app.apply(Event::AutoModChanged {
        server: SERVER.into(),
        result: Ok(vec![spam.clone()]),
    });
    assert!(!page(&app).may_set_up(3), "one of a kind");
    // Custom words wait for their words.
    app.dispatch(Action::AutoMod(AutoModInput::SetUp(1)));
    assert!(!page(&app).draft.as_ref().unwrap().ready());
    app.dispatch(Action::AutoMod(AutoModInput::Words(
        "cat, dog\n tiger* ".into(),
    )));
    let effects = app.dispatch(Action::AutoMod(AutoModInput::Save));
    assert_eq!(
        asked(&effects),
        Some(&AutoModAction::Create {
            trigger: 1,
            keywords: vec!["cat".into(), "dog".into(), "tiger*".into()],
            presets: vec![1, 2, 3],
            mention_limit: 20,
        })
    );
    app.apply(Event::AutoModChanged {
        server: SERVER.into(),
        result: Err("Invalid Form Body".into()),
    });
    assert_eq!(
        page(&app).draft.as_ref().unwrap().error.as_deref(),
        Some("Invalid Form Body")
    );
    app.dispatch(Action::AutoMod(AutoModInput::Cancel));
    let effects = app.dispatch(Action::AutoMod(AutoModInput::Enable("1".into(), false)));
    assert_eq!(
        asked(&effects),
        Some(&AutoModAction::Enable {
            id: "1".into(),
            enabled: false
        })
    );
    app.apply(Event::AutoModChanged {
        server: SERVER.into(),
        result: Ok(vec![AutoModRule {
            enabled: false,
            ..spam
        }]),
    });
    app.dispatch(Action::AutoMod(AutoModInput::Delete("1".into())));
    let effects = app.dispatch(Action::AutoMod(AutoModInput::ConfirmDelete));
    assert_eq!(asked(&effects), Some(&AutoModAction::Delete("1".into())));
}
