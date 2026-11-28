//! Community, Discovery and Apps in a Discord server's settings.

use serde_json::json;

use super::*;
use crate::chat::{
    CommunityAction, DiscoveryRequirements, GuildSettings, ServerApp, ServerSettingsPage,
    SettingsSection,
};
use obsidian_discord::ready::permission;

const SERVER: &str = "discord:10";

fn open(section: SettingsSection, page: ServerSettingsPage) -> Application {
    let mut app = discord_server();
    change_server(&mut app, |server| {
        server.put_role(&json!({"id": "20", "name": "Mods", "position": 2,
                                "permissions": permission::MANAGE_GUILD.to_string()}));
    });
    app.dispatch(Action::OpenServerSettings(SERVER.into()));
    app.dispatch(Action::ServerSettingsSection(section));
    app.apply(Event::ServerSettingsLoaded {
        server: SERVER.into(),
        section,
        result: Ok(page),
    });
    app
}

fn community(app: &Application) -> &CommunityPage {
    match &app.state.server_settings.as_ref().unwrap().page {
        Some(SettingsPage::Community(page) | SettingsPage::Discovery(page)) => page,
        _ => panic!("Community isn't open"),
    }
}

fn asked(effects: &[Effect]) -> Option<&CommunityAction> {
    match effects {
        [Effect::Backend(Command::Discord(DiscordCommand::Community { server, action, .. }))]
            if server == SERVER =>
        {
            Some(action.as_ref())
        }
        _ => None,
    }
}

#[test]
fn community_waits_for_its_channels_then_turns_on_and_off() {
    let mut app = open(
        SettingsSection::Community,
        ServerSettingsPage::Guild(GuildSettings::default()),
    );
    let sections = app.settings_sections(SERVER);
    assert!(
        sections.contains(&SettingsSection::Community) && sections.contains(&SettingsSection::Apps)
    );
    assert_eq!(
        app.text_channels(SERVER)
            .iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>(),
        ["general", "news", "memes"]
    );
    assert!(
        app.dispatch(Action::Community(CommunityInput::Enable))
            .is_empty()
    );
    // Before Community is on, a channel is only chosen.
    assert!(
        app.dispatch(Action::Community(CommunityInput::Rules("11".into())))
            .is_empty()
    );
    app.dispatch(Action::Community(CommunityInput::Updates("12".into())));
    let effects = app.dispatch(Action::Community(CommunityInput::Enable));
    assert_eq!(
        asked(&effects),
        Some(&CommunityAction::Enable {
            rules: "11".into(),
            updates: "12".into()
        })
    );
    let on = GuildSettings {
        features: vec!["COMMUNITY".into()],
        rules_channel: Some("11".into()),
        updates_channel: Some("12".into()),
        verification_level: 1,
        explicit_content_filter: 2,
        ..Default::default()
    };
    app.apply(Event::CommunityChanged {
        server: SERVER.into(),
        result: Ok(on),
    });
    assert!(community(&app).community());
    // Once on, a channel saves as it's picked.
    let effects = app.dispatch(Action::Community(CommunityInput::Rules("13".into())));
    assert!(matches!(
        asked(&effects),
        Some(CommunityAction::Channels { rules: Some(rules), updates: None }) if rules == "13"
    ));
    app.apply(Event::CommunityChanged {
        server: SERVER.into(),
        result: Err("Missing Permissions".into()),
    });
    assert!(
        app.dispatch(Action::Community(CommunityInput::Disable))
            .is_empty()
    );
    assert!(community(&app).disabling);
    let effects = app.dispatch(Action::Community(CommunityInput::ConfirmDisable));
    assert_eq!(asked(&effects), Some(&CommunityAction::Disable));
}

#[test]
fn discovery_waits_for_its_requirements_and_apps_ask_before_going() {
    let settings = GuildSettings {
        features: vec!["COMMUNITY".into()],
        ..Default::default()
    };
    let mut app = open(
        SettingsSection::Discovery,
        ServerSettingsPage::Discovery {
            settings: settings.clone(),
            requirements: Some(DiscoveryRequirements::default()),
        },
    );
    assert!(
        app.dispatch(Action::Community(CommunityInput::Discoverable(true)))
            .is_empty()
    );
    let mut app = open(
        SettingsSection::Discovery,
        ServerSettingsPage::Discovery {
            settings,
            requirements: Some(DiscoveryRequirements {
                sufficient: true,
                ..Default::default()
            }),
        },
    );
    let effects = app.dispatch(Action::Community(CommunityInput::Discoverable(true)));
    assert_eq!(asked(&effects), Some(&CommunityAction::Discoverable(true)));

    let helper = ServerApp {
        id: "5".into(),
        name: "Helper".into(),
        ..Default::default()
    };
    let mut app = open(
        SettingsSection::Apps,
        ServerSettingsPage::Apps(vec![helper]),
    );
    assert!(
        app.dispatch(Action::Apps(AppInput::Remove("5".into())))
            .is_empty()
    );
    let effects = app.dispatch(Action::Apps(AppInput::ConfirmRemove));
    assert!(matches!(
        effects.as_slice(),
        [Effect::Backend(Command::Discord(DiscordCommand::RemoveApp { app, .. }))] if app == "5"
    ));
    app.apply(Event::AppsChanged {
        server: SERVER.into(),
        result: Ok(vec![]),
    });
    match &app.state.server_settings.as_ref().unwrap().page {
        Some(SettingsPage::Apps(page)) => assert!(page.apps.is_empty() && page.removing.is_none()),
        _ => panic!("Apps isn't open"),
    }
}
