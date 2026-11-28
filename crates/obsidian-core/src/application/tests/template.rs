//! Server Template in a Discord server's settings.

use serde_json::json;

use super::*;
use crate::chat::{ServerSettingsPage, ServerTemplate, SettingsSection, TemplateAction};
use obsidian_discord::ready::permission;

const SERVER: &str = "discord:10";

fn open() -> Application {
    let mut app = discord_server();
    change_server(&mut app, |server| {
        server.put_role(&json!({"id": "20", "name": "Mods", "position": 2,
                                "permissions": permission::MANAGE_GUILD.to_string()}));
    });
    app.dispatch(Action::OpenServerSettings(SERVER.into()));
    app.dispatch(Action::ServerSettingsSection(SettingsSection::Template));
    app.apply(Event::ServerSettingsLoaded {
        server: SERVER.into(),
        section: SettingsSection::Template,
        result: Ok(ServerSettingsPage::Template(None)),
    });
    app
}

fn page(app: &Application) -> &TemplatePage {
    match &app.state.server_settings.as_ref().unwrap().page {
        Some(SettingsPage::Template(page)) => page,
        _ => panic!("Server Template isn't open"),
    }
}

fn asked(effects: &[Effect]) -> Option<&TemplateAction> {
    match effects {
        [Effect::Backend(Command::Discord(DiscordCommand::Template { server, action }))]
            if server == SERVER =>
        {
            Some(action)
        }
        _ => None,
    }
}

#[test]
fn a_template_is_generated_renamed_synced_and_deleted() {
    let mut app = open();
    assert!(
        app.settings_sections(SERVER)
            .contains(&SettingsSection::Template)
    );
    assert!(!page(&app).may_save(), "it needs a title");
    app.dispatch(Action::Template(TemplateInput::Name(" Friends ".into())));
    let effects = app.dispatch(Action::Template(TemplateInput::Save));
    assert_eq!(
        asked(&effects),
        Some(&TemplateAction::Create {
            name: "Friends".into(),
            description: String::new()
        })
    );
    let made = ServerTemplate {
        code: "abc".into(),
        name: "Friends".into(),
        link: "https://discord.new/abc".into(),
        dirty: true,
        ..Default::default()
    };
    app.apply(Event::TemplateChanged {
        server: SERVER.into(),
        result: Ok(Some(made.clone())),
    });
    assert!(!page(&app).may_save(), "nothing changed since");
    let effects = app.dispatch(Action::Template(TemplateInput::Sync));
    assert_eq!(asked(&effects), Some(&TemplateAction::Sync("abc".into())));
    app.apply(Event::TemplateChanged {
        server: SERVER.into(),
        result: Err("Unknown Guild Template".into()),
    });
    assert_eq!(page(&app).error.as_deref(), Some("Unknown Guild Template"));
    assert!(
        app.dispatch(Action::Template(TemplateInput::Delete))
            .is_empty()
    );
    let effects = app.dispatch(Action::Template(TemplateInput::ConfirmDelete));
    assert_eq!(asked(&effects), Some(&TemplateAction::Delete("abc".into())));
    app.apply(Event::TemplateChanged {
        server: SERVER.into(),
        result: Ok(None),
    });
    assert!(page(&app).template.is_none() && page(&app).name.is_empty());
}
