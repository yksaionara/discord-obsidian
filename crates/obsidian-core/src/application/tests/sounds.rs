//! Soundboard in a Discord server's settings.

use serde_json::json;

use super::*;
use crate::chat::{ServerSettingsPage, ServerSound, SettingsSection, SoundsAction};
use obsidian_discord::ready::permission;

const SERVER: &str = "discord:10";

fn open() -> Application {
    let mut app = discord_server();
    change_server(&mut app, |server| {
        server.put_role(&json!({"id": "20", "name": "Mods", "position": 2,
                                "permissions": permission::MANAGE_GUILD_EXPRESSIONS.to_string()}));
    });
    app.dispatch(Action::OpenServerSettings(SERVER.into()));
    app.dispatch(Action::ServerSettingsSection(SettingsSection::Sounds));
    app.apply(Event::ServerSettingsLoaded {
        server: SERVER.into(),
        section: SettingsSection::Sounds,
        result: Ok(ServerSettingsPage::Sounds {
            sounds: vec![sound("7", "horn")],
            premium_tier: 0,
        }),
    });
    app
}

fn sound(id: &str, name: &str) -> ServerSound {
    ServerSound {
        id: id.into(),
        name: name.into(),
        volume: 50,
        available: true,
        ..Default::default()
    }
}

fn page(app: &Application) -> &SoundsPage {
    match &app.state.server_settings.as_ref().unwrap().page {
        Some(SettingsPage::Sounds(page)) => page,
        _ => panic!("Soundboard isn't open"),
    }
}

fn asked(effects: &[Effect]) -> Option<&SoundsAction> {
    match effects {
        [Effect::Backend(Command::Discord(DiscordCommand::Sounds { server, action }))]
            if server == SERVER =>
        {
            Some(action.as_ref())
        }
        _ => None,
    }
}

#[test]
fn sounds_upload_from_a_file_change_and_delete() {
    let mut app = open();
    assert!(
        app.settings_sections(SERVER)
            .contains(&SettingsSection::Sounds)
    );
    assert_eq!(page(&app).slots(), 8);
    app.dispatch(Action::Sounds(SoundInput::Upload));
    assert!(
        !page(&app).draft.as_ref().unwrap().ready(),
        "it needs a file"
    );
    app.dispatch(Action::Sounds(SoundInput::File(
        "/sounds/drum roll.mp3".into(),
    )));
    let draft = page(&app).draft.as_ref().unwrap();
    assert_eq!(draft.name, "drum roll", "named after its file");
    app.dispatch(Action::Sounds(SoundInput::Volume(80)));
    let effects = app.dispatch(Action::Sounds(SoundInput::Save));
    assert_eq!(
        asked(&effects),
        Some(&SoundsAction::Create {
            name: "drum roll".into(),
            emoji: String::new(),
            volume: 80,
            file: "/sounds/drum roll.mp3".into()
        })
    );
    // Refused, the dialog stays and says why.
    app.apply(Event::SoundsChanged {
        server: SERVER.into(),
        result: Err("That file is over 512 KB".into()),
    });
    let draft = page(&app).draft.as_ref().unwrap();
    assert!(!draft.saving && draft.error.is_some());
    app.dispatch(Action::Sounds(SoundInput::Save));
    app.apply(Event::SoundsChanged {
        server: SERVER.into(),
        result: Ok(vec![sound("7", "horn"), sound("8", "drum roll")]),
    });
    assert!(page(&app).draft.is_none());
    // An edit keeps its file.
    app.dispatch(Action::Sounds(SoundInput::Edit("7".into())));
    app.dispatch(Action::Sounds(SoundInput::Emoji("\u{1F4EF}".into())));
    let effects = app.dispatch(Action::Sounds(SoundInput::Save));
    assert!(matches!(
        asked(&effects),
        Some(SoundsAction::Change { id, volume: 50, .. }) if id == "7"
    ));
    app.apply(Event::SoundsChanged {
        server: SERVER.into(),
        result: Ok(vec![sound("7", "horn"), sound("8", "drum roll")]),
    });
    app.dispatch(Action::Sounds(SoundInput::Delete("8".into())));
    let effects = app.dispatch(Action::Sounds(SoundInput::ConfirmDelete));
    assert_eq!(asked(&effects), Some(&SoundsAction::Delete("8".into())));
    app.apply(Event::SoundsChanged {
        server: SERVER.into(),
        result: Ok(vec![sound("7", "horn")]),
    });
    assert!(page(&app).deleting.is_none());
}
