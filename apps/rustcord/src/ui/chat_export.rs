//! A local snapshot of an open channel. Export only the store's delivered
//! messages, never drafts, deleted text, edit history or live media URLs.

use super::guild_menu::{dialog, footer, radio_row, secondary};
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use discord::model::{Id, Message};
use eframe::egui;
use std::io::{self, Write};

#[derive(Clone, Copy, Default, PartialEq)]
enum Format { #[default] Html, Markdown, Json }

impl Format {
    fn extension(self) -> &'static str {
        match self { Self::Html => "html", Self::Markdown => "md", Self::Json => "json" }
    }
}

fn key() -> egui::Id { egui::Id::new("export_loaded_messages") }

fn delivered(m: &&Message) -> bool {
    !m.meta.deleted && !m.meta.pending && !m.meta.failed
}

impl RustCord {
    pub(super) fn open_chat_export(&self, ch: Id) {
        let me = self.store.me_id();
        self.ctx.data_mut(|d| d.insert_temp(key(), (me, ch, Format::Html)));
    }

    pub(super) fn chat_export_ui(&mut self, ctx: &egui::Context) {
        let Some((me, ch, mut format)) = ctx.data_mut(|d| d.remove_temp::<(Option<Id>, Id, Format)>(key())) else { return };
        let Some(channel) = self.store.channels.get(&ch) else { return };
        if me != self.store.me_id() || self.store.is_hidden(channel) { return; }
        let name = self.store.label(channel);
        let list = self.store.messages.get(&ch).map_or(&[][..], |cm| cm.list.as_slice());
        let count = list.iter().filter(delivered).count();
        let t = self.theme.clone();
        let (mut save, mut cancel) = (false, false);
        let width = (ctx.screen_rect().width() - 96.0).clamp(220.0, 440.0);
        let closed = dialog(ctx, &t, "Export Chat", Some(&name), width, |ui| {
            let muted = |text: String| egui::RichText::new(text).size(14.0).color(t.text_muted);
            ui.label(muted(trf("Loaded messages: {count}", &[("count", &count)])).color(t.text_normal));
            ui.label(muted(tr("Scroll up in the conversation to load more messages. Exporting won't fetch messages or download attachments.").into()));
            ui.add_space(12.0);
            for (value, label) in [(Format::Html, "Web page (HTML)"), (Format::Markdown, "Markdown"), (Format::Json, "JSON")] {
                if radio_row(ui, &t, label, format == value) {
                    format = value;
                }
            }
            ui.add_space(16.0);
            footer(ui, |ui| {
                save = super::button::Button::primary("Save As…").enabled(count > 0).show(ui, &t).clicked();
                cancel = secondary(ui, &t, "Cancel").clicked();
            });
        });
        if closed || cancel { return; }
        if save {
            let ext = format.extension();
            if let Some(path) = rfd::FileDialog::new().set_title(tr("Export Chat"))
                .add_filter(ext, &[ext]).set_file_name(format!("chat-{ch}.{ext}")).save_file() {
                let result = std::fs::File::create(path).and_then(|file| {
                    let mut writer = io::BufWriter::new(file);
                    write_chat(&mut writer, format, &name, list)?;
                    writer.flush()
                });
                match result {
                    Ok(()) => { self.toast(tr("Chat exported"), false); return; }
                    Err(e) => self.toast(trf("Couldn't save the chat: {error}", &[("error", &e)]), true),
                }
            }
        }
        ctx.data_mut(|d| d.insert_temp(key(), (me, ch, format)));
    }
}

// No raw HTML or remote resources, including in names and filenames.
// Markdown also escapes link and emphasis punctuation from message text.
fn escaped(s: &str, markdown: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' if markdown => out.push_str("  \n"),
            c if markdown && c.is_ascii_punctuation() => { out.push('\\'); out.push(c); }
            c => out.push(c),
        }
    }
    out
}

const HEAD: &str = r#"<!doctype html><html><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>
body{font:16px/1.5 system-ui;background:#202126;color:#eee;max-width:52rem;padding:1rem;margin:auto;overflow-wrap:anywhere}
h1{font-size:1.3rem}article{padding:1rem 0;border-top:1px solid #555}
b{color:#aab9ff}time,small{font-size:.8rem;color:#bfc2cc}p{white-space:pre-wrap;margin:.2rem 0}
@media(prefers-color-scheme:light),print{body{background:white;color:#222}b{color:#244390}time,small{color:#555}}
</style>"#;

fn write_chat(w: &mut impl Write, format: Format, name: &str, messages: &[Message]) -> io::Result<()> {
    let md = format == Format::Markdown;
    let escape = |s: &str| escaped(s, md);
    let title = escape(name);
    match format {
        Format::Html => writeln!(w, "{HEAD}<title>{title}</title></head><body><h1>{title}</h1>")?,
        Format::Markdown => writeln!(w, "# {title}\n")?,
        Format::Json => {
            write!(w, "{{\"channel\":")?;
            serde_json::to_writer(&mut *w, name)?;
            write!(w, ",\"messages\":[")?;
        }
    }
    for (i, m) in messages.iter().filter(delivered).enumerate() {
        let mut extras = Vec::new();
        for a in &m.attachments {
            extras.push(format!("{} ({})", a.filename, super::human_size(a.size)));
            if let Some(alt) = &a.description { extras.push(alt.clone()); }
        }
        for sticker in &m.sticker_items { extras.push(format!(":{}:", sticker.name)); }
        for embed in &m.embeds {
            extras.extend(embed.title.iter().chain(&embed.description).cloned());
        }
        for r in &m.reactions {
            extras.push(format!("{} × {}", r.emoji.name.as_deref().unwrap_or(""), r.count));
        }
        if format == Format::Json {
            if i > 0 { write!(w, ",")?; }
            serde_json::to_writer(&mut *w, &serde_json::json!({
                "id": m.id, "channel_id": m.channel_id, "author_id": m.author.id,
                "author": m.display_name(), "timestamp": m.timestamp, "edited_timestamp": m.edited_timestamp,
                "content": m.content, "extras": extras
            }))?;
        } else if md {
            writeln!(w, "**{}** · {}  \n{}", escape(m.display_name()), escape(&m.timestamp), escape(&m.content))?;
            for line in extras { writeln!(w, "\n> {}", escape(&line))?; }
            writeln!(w)?;
        } else {
            writeln!(w, "<article><b>{}</b> <time>{}</time><p>{}</p>", escape(m.display_name()), escape(&m.timestamp), escape(&m.content))?;
            for line in extras { writeln!(w, "<small>{}</small><br>", escape(&line))?; }
            writeln!(w, "</article>")?;
        }
    }
    match format {
        Format::Html => writeln!(w, "</body></html>"),
        Format::Json => writeln!(w, "]}}"),
        Format::Markdown => Ok(()),
    }
}

#[test]
fn exports_treat_messages_as_text_and_skip_unsent_content() {
    let mut m = Message { content: "<script>\"&\n![x](url)".into(), ..Default::default() };
    m.author.username = "</b><img>".into();
    let mut draft = Message { content: "unsent".into(), ..Default::default() };
    draft.meta.pending = true;
    let list = [m, draft];
    for format in [Format::Html, Format::Markdown, Format::Json] {
        let mut output = Vec::new();
        write_chat(&mut output, format, "</title>", &list).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(!text.contains("unsent"));
        if format == Format::Json {
            let saved: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(saved["messages"][0]["content"], list[0].content);
        } else {
            assert!(!text.contains("<script>") && !text.contains("<img>"));
            assert!(text.contains("&lt;script&gt;"));
            if format == Format::Markdown { assert!(!text.contains("![x]")); }
        }
    }
}
