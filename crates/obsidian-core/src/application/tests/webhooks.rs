//! Webhooks in a Discord server's settings.

use serde_json::json;

use super::*;
use crate::chat::{ServerSettingsPage, ServerWebhook, SettingsSection, WebhooksAction};
use obsidian_discord::ready::permission;

const SERVER: &str = "discord:10";

/// Webhooks open, for Alice holding Manage Webhooks.
fn open() -> Application {
    let mut app = discord_server();
    change_server(&mut app, |server| {
        server.put_role(&json!({"id": "20", "name": "Mods", "position": 2,
                                "permissions": permission::MANAGE_WEBHOOKS.to_string()}));
    });
    app.dispatch(Action::OpenServerSettings(SERVER.into()));
    app
}

fn webhook(id: &str, name: &str) -> ServerWebhook {
    ServerWebhook {
        id: id.into(),
        name: name.into(),
        channel: "11".into(),
        created_ms: id.parse().unwrap(),
        url: Some(format!("https://discord.com/api/webhooks/{id}/token")),
        ..Default::default()
    }
}

fn page(app: &Application) -> &WebhooksPage {
    match &app.state.server_settings.as_ref().unwrap().page {
        Some(SettingsPage::Webhooks(page)) => page,
        _ => panic!("Webhooks isn't open"),
    }
}

fn asked(effects: &[Effect]) -> Option<&WebhooksAction> {
    match effects {
        [Effect::Backend(Command::Discord(DiscordCommand::Webhooks { server, action }))]
            if server == SERVER =>
        {
            Some(action)
        }
        _ => None,
    }
}

#[test]
fn webhooks_list_make_rename_move_and_delete() {
    let mut app = open();
    assert_eq!(app.settings_sections(SERVER), [SettingsSection::Webhooks]);
    assert_eq!(
        app.webhook_channels(SERVER)
            .iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>(),
        ["general", "news", "memes"],
        "text channels, not the voice channel"
    );
    app.apply(Event::ServerSettingsLoaded {
        server: SERVER.into(),
        section: SettingsSection::Webhooks,
        result: Ok(ServerSettingsPage::Webhooks(vec![webhook("5", "Deploys")])),
    });
    // New Webhook makes one in the first channel; it opens once it's there.
    let effects = app.dispatch(Action::Webhooks(WebhookInput::Create));
    assert_eq!(
        asked(&effects),
        Some(&WebhooksAction::Create {
            channel: "11".into()
        })
    );
    assert!(
        app.dispatch(Action::Webhooks(WebhookInput::Create))
            .is_empty(),
        "one at a time"
    );
    app.apply(Event::WebhooksChanged {
        server: SERVER.into(),
        made: true,
        result: Ok(vec![webhook("5", "Deploys"), webhook("6", "Spidey Bot")]),
    });
    assert_eq!(page(&app).open.as_deref(), Some("6"));
    assert_eq!(page(&app).name, "Spidey Bot");
    // A name saves as it's committed, not while it's the same.
    assert!(
        app.dispatch(Action::Webhooks(WebhookInput::SaveName))
            .is_empty()
    );
    app.dispatch(Action::Webhooks(WebhookInput::Name(" Alerts ".into())));
    let effects = app.dispatch(Action::Webhooks(WebhookInput::SaveName));
    assert_eq!(
        asked(&effects),
        Some(&WebhooksAction::Change {
            id: "6".into(),
            name: Some("Alerts".into()),
            channel: None
        })
    );
    app.apply(Event::WebhooksChanged {
        server: SERVER.into(),
        made: false,
        result: Err("Missing Permissions".into()),
    });
    assert_eq!(page(&app).error.as_deref(), Some("Missing Permissions"));
    let effects = app.dispatch(Action::Webhooks(WebhookInput::Channel("13".into())));
    assert!(matches!(
        asked(&effects),
        Some(WebhooksAction::Change { channel: Some(channel), .. }) if channel == "13"
    ));
    app.apply(Event::WebhooksChanged {
        server: SERVER.into(),
        made: false,
        result: Ok(vec![webhook("5", "Deploys"), webhook("6", "Spidey Bot")]),
    });
    // Delete asks first.
    assert!(
        app.dispatch(Action::Webhooks(WebhookInput::Delete))
            .is_empty()
    );
    assert!(page(&app).deleting);
    let effects = app.dispatch(Action::Webhooks(WebhookInput::ConfirmDelete));
    assert_eq!(asked(&effects), Some(&WebhooksAction::Delete("6".into())));
    app.apply(Event::WebhooksChanged {
        server: SERVER.into(),
        made: false,
        result: Ok(vec![webhook("5", "Deploys")]),
    });
    assert!(page(&app).open.is_none() && !page(&app).deleting);
}
