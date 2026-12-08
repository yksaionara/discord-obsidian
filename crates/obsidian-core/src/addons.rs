//! The add-ons that change what this account sends, and add to a message's
//! menu, as Settings > Add-ons switches them: Text Replace, Send Timestamps,
//! Unindent, Silent Message Toggle, Anonymise File Names, Translate, Reverse
//! Image Search and Always Trust. Ported from RustCord's Rencord plugins, which port Vencord's.
//!
//! Each runs on the text or files of one message as it's sent, so none of
//! them costs anything between sends. Show Me Your Name is the exception: it
//! changes how Discord messages draw their author, through a switch the
//! Discord backend reads as it renders them.

use std::{
    borrow::Cow,
    sync::atomic::{AtomicBool, Ordering},
};

use chrono::{DateTime, Local, NaiveDate, NaiveTime, TimeZone};

/// The add-ons' switches and settings, as Settings > Add-ons sets them. All
/// are off until switched on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Addons {
    /// Text Replace's rules, one `find => replace` a line, while it's on.
    pub text_replace: Option<String>,
    /// Text Replace also rewrites edits.
    pub replace_edits: bool,
    /// `` `18:30` `` becomes a timestamp Discord shows in each reader's time.
    pub send_timestamps: bool,
    /// Code blocks lose the indentation all their lines share.
    pub unindent: bool,
    /// Discord messages go as `@silent` ones do, notifying nobody.
    pub silent: bool,
    /// Show Me Your Name: Discord messages show their author's username
    /// after the name they go by.
    pub show_usernames: bool,
    /// Files go under a new name, while it's on.
    pub anonymise: Option<Anonymise>,
    /// Translate's language, while it's on: a code such as `en` or `pt-BR`.
    pub translate: Option<String>,
    /// Reverse Image Search's engine, while it's on.
    pub image_search: Option<Engine>,
    /// Masked links open without asking first.
    pub always_trust: bool,
    /// Typing Indicator: dots by a conversation in the list while someone
    /// types there.
    pub typing_indicator: bool,
    /// Better NSFW Tag: age-restricted channels are marked NSFW in the list.
    pub nsfw_tag: bool,
    /// Spotify Controls: what this account's Spotify plays, with its
    /// controls, above the account panel.
    pub spotify_controls: bool,
}

impl Addons {
    /// `text` as the add-ons send it, or as they edit a message to.
    pub fn outgoing<'a>(&self, text: &'a str, editing: bool) -> Cow<'a, str> {
        self.outgoing_at(text, editing, Local::now())
    }

    fn outgoing_at<'a>(&self, text: &'a str, editing: bool, now: DateTime<Local>) -> Cow<'a, str> {
        let mut text = Cow::Borrowed(text);
        if let Some(rules) = self.text_replace.as_deref()
            && (!editing || self.replace_edits)
            && let Some(replaced) = replace(&text, rules)
        {
            text = Cow::Owned(replaced);
        }
        if self.send_timestamps
            && !editing
            && let Some(stamped) = timestamps(&text, now)
        {
            text = Cow::Owned(stamped);
        }
        if self.unindent
            && let Some(unindented) = unindent(&text)
        {
            text = Cow::Owned(unindented);
        }
        text
    }

    /// The name a file of this name goes under, if Anonymise File Names
    /// renames it; `nth` tells a message's files apart.
    pub fn upload_name(&self, name: &str, nth: usize) -> Option<String> {
        let anonymise = self.anonymise.as_ref()?;
        let stem = match anonymise {
            Anonymise::Random => random_name(RANDOM_LENGTH, nth),
            Anonymise::Same(stem) if !stem.trim().is_empty() => stem.trim().to_owned(),
            Anonymise::Same(_) => "image".to_owned(),
            Anonymise::Time => Local::now().timestamp_millis().to_string(),
        };
        Some(renamed(name, &stem))
    }

    /// Google Translate opened on `text`, in Translate's language, if it's on.
    pub fn translate_link(&self, text: &str) -> Option<String> {
        let target = self.translate.as_deref()?;
        (!text.trim().is_empty()).then(|| translate_link(target, text))
    }

    /// The picture at `picture` searched for with Reverse Image Search's
    /// engine, if it's on and the picture is on the web.
    pub fn image_search_link(&self, picture: &str) -> Option<String> {
        let engine = self.image_search?;
        picture
            .starts_with("https://")
            .then(|| format!("{}{}", engine.address(), query_encode(picture)))
    }
}

/// What Anonymise File Names calls a file instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Anonymise {
    /// Seven random letters and digits.
    Random,
    /// Always this name.
    Same(String),
    /// The time it's sent, in milliseconds.
    Time,
}

/// How many letters a random name has, as Vencord's default.
const RANDOM_LENGTH: usize = 7;

/// Where Reverse Image Search looks a picture up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Engine {
    #[default]
    Google,
    Yandex,
    TinEye,
    Bing,
    SauceNao,
    Iqdb,
}

impl Engine {
    /// In the order Settings lists them.
    pub const ALL: [Engine; 6] = [
        Engine::Google,
        Engine::Yandex,
        Engine::TinEye,
        Engine::Bing,
        Engine::SauceNao,
        Engine::Iqdb,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Engine::Google => "Google Lens",
            Engine::Yandex => "Yandex",
            Engine::TinEye => "TinEye",
            Engine::Bing => "Bing",
            Engine::SauceNao => "SauceNAO",
            Engine::Iqdb => "IQDB",
        }
    }

    /// The search page the picture's address is added to.
    fn address(self) -> &'static str {
        match self {
            Engine::Google => "https://lens.google.com/uploadbyurl?url=",
            Engine::Yandex => "https://yandex.com/images/search?rpt=imageview&url=",
            Engine::TinEye => "https://www.tineye.com/search?url=",
            Engine::Bing => {
                "https://www.bing.com/images/search?view=detailv2&iss=sbi&form=SBIVSP&sbisrc=UrlPaste&q=imgurl:"
            }
            Engine::SauceNao => "https://saucenao.com/search.php?url=",
            Engine::Iqdb => "https://iqdb.org/?url=",
        }
    }
}

/// `text` with each of `rules` applied in turn, if any matched. A rule is a
/// line `find => replace`; blank lines, lines starting `//` and lines with
/// nothing to find are skipped.
// Off until the window switches it on.
static SHOW_USERNAMES: AtomicBool = AtomicBool::new(false);

/// Switches Show Me Your Name: a Discord message's author shows their
/// username after the name they go by there.
pub fn set_show_usernames(on: bool) {
    SHOW_USERNAMES.store(on, Ordering::Relaxed);
}

pub fn show_usernames() -> bool {
    SHOW_USERNAMES.load(Ordering::Relaxed)
}

/// The author line Show Me Your Name draws: `Ann (ann_99)`, or the name
/// alone when the username says the same.
pub fn with_username(name: String, username: Option<&str>) -> String {
    match username {
        Some(username) if !username.is_empty() && !username.eq_ignore_ascii_case(&name) => {
            format!("{name} ({username})")
        }
        _ => name,
    }
}

fn replace(text: &str, rules: &str) -> Option<String> {
    let mut replaced: Option<String> = None;
    for line in rules.lines() {
        let line = line.trim();
        if line.starts_with("//") {
            continue;
        }
        let Some((find, with)) = line.split_once("=>") else {
            continue;
        };
        let find = find.trim();
        let now = replaced.as_deref().unwrap_or(text);
        if !find.is_empty() && now.contains(find) {
            replaced = Some(now.replace(find, with.trim()));
        }
    }
    replaced
}

/// `text` with each `` `HH:MM` `` (or `` `H:MM PM` ``) made a Discord
/// timestamp for today, or tomorrow once today's has passed, if it has any.
fn timestamps(text: &str, now: DateTime<Local>) -> Option<String> {
    let mut out = String::new();
    let mut rest = text;
    let mut changed = false;
    while let Some(open) = rest.find('`') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('`') else { break };
        // A longer run of backticks is code, left as it is.
        let inner = &after[..close];
        match (!inner.is_empty() && inner.len() <= 8)
            .then(|| stamp(inner, now))
            .flatten()
        {
            Some(stamp) => {
                out.push_str(&rest[..open]);
                out.push_str(&stamp);
                rest = &after[close + 1..];
                changed = true;
            }
            None => {
                out.push_str(&rest[..=open]);
                rest = after;
            }
        }
    }
    changed.then(|| {
        out.push_str(rest);
        out
    })
}

/// `<t:…:t>` for one clock time between backticks, as Vencord's
/// SendTimestamps reads it.
fn stamp(inner: &str, now: DateTime<Local>) -> Option<String> {
    let upper = inner.to_ascii_uppercase();
    let (clock, pm) = match upper.strip_suffix("AM").or(upper.strip_suffix("PM")) {
        Some(clock) => (clock.trim_end(), Some(upper.ends_with("PM"))),
        None => (upper.as_str(), None),
    };
    let (hours, minutes) = clock.split_once(':')?;
    if !(1..=2).contains(&hours.len())
        || minutes.len() != 2
        || !hours
            .bytes()
            .chain(minutes.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let (hour, minute): (u32, u32) = (hours.parse().ok()?, minutes.parse().ok()?);
    if minute > 59 {
        return None;
    }
    let (hour, tomorrow) = match pm {
        Some(_) if !(1..=12).contains(&hour) => return None,
        Some(pm) => ((hour % 12) + if pm { 12 } else { 0 }, false),
        // 24:00 is tomorrow's midnight.
        None if hour == 24 && minute == 0 => (0, true),
        None if hour <= 23 => (hour, false),
        None => return None,
    };
    let time = NaiveTime::from_hms_opt(hour, minute, 0)?;
    let today = now.date_naive();
    let mut date = if tomorrow { today.succ_opt()? } else { today };
    let mut at = local(date, time)?;
    if at < now {
        date = date.succ_opt()?;
        at = local(date, time)?;
    }
    Some(format!("<t:{}:t>", at.timestamp()))
}

fn local(date: NaiveDate, time: NaiveTime) -> Option<DateTime<Local>> {
    Local.from_local_datetime(&date.and_time(time)).earliest()
}

/// `text` with every fenced code block's shared indentation taken out, if
/// one had any.
fn unindent(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("```") {
        let after = &rest[open + 3..];
        let Some(close) = after.find("```") else {
            break;
        };
        out.push_str(&rest[..open + 3]);
        dedent(&after[..close], &mut out);
        out.push_str("```");
        rest = &after[close + 3..];
    }
    out.push_str(rest);
    (out != text).then_some(out)
}

/// A block's inside, its language line kept, without the indentation its
/// lines share, onto `out`.
fn dedent(block: &str, out: &mut String) {
    let (head, body) = match block.split_once('\n') {
        Some((head, body)) => (Some(head), body),
        None => (None, block),
    };
    let indent = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let shared = body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(indent)
        .min()
        .unwrap_or(0);
    if let Some(head) = head {
        out.push_str(head);
        out.push('\n');
    }
    for (index, line) in body.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(if line.trim().is_empty() {
            line.trim_start_matches([' ', '\t'])
        } else {
            &line[shared..]
        });
    }
}

/// `name` with its stem `stem`: its extension and a leading `SPOILER_` stay.
fn renamed(name: &str, stem: &str) -> String {
    const SPOILER: &str = "SPOILER_";
    let (spoiler, rest) = match name.strip_prefix(SPOILER) {
        Some(rest) => (SPOILER, rest),
        None => ("", name),
    };
    // `.bashrc` has no extension, and `a.tar.gz` keeps `.gz`, as in Vencord.
    let extension = rest
        .rfind('.')
        .filter(|&at| at > 0)
        .map_or("", |at| &rest[at..]);
    format!("{spoiler}{stem}{extension}")
}

/// `length` random letters and digits.
fn random_name(length: usize, nth: usize) -> String {
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let random = uuid::Uuid::new_v4();
    random
        .as_bytes()
        .iter()
        .cycle()
        .skip(nth % 16)
        .take(length)
        .map(|&byte| LETTERS[usize::from(byte) % LETTERS.len()] as char)
        .collect()
}

/// Google Translate on `text`, into `target`, or English if that isn't a
/// language code.
fn translate_link(target: &str, text: &str) -> String {
    let target = target.trim();
    let target = if !target.is_empty()
        && target.len() <= 8
        && target.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
    {
        target
    } else {
        "en"
    };
    // Cut, so the address stays a size browsers take.
    let end = text
        .char_indices()
        .nth(4000)
        .map_or(text.len(), |(at, _)| at);
    format!(
        "https://translate.google.com/?sl=auto&tl={target}&op=translate&text={}",
        query_encode(&text[..end])
    )
}

/// `text` as a form-encoded query value.
fn query_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_username_follows_a_name_it_differs_from() {
        assert_eq!(with_username("Ann".into(), Some("ann_99")), "Ann (ann_99)");
        assert_eq!(with_username("ann".into(), Some("Ann")), "ann");
        assert_eq!(with_username("Ann".into(), None), "Ann");
        assert_eq!(with_username("Ann".into(), Some("")), "Ann");
    }

    fn at(day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 7, day, hour, minute, 0)
            .unwrap()
    }

    fn stamped(day: u32, hour: u32, minute: u32) -> String {
        format!("<t:{}:t>", at(day, hour, minute).timestamp())
    }

    #[test]
    fn text_replace_runs_its_rules_in_order_and_skips_the_rest() {
        let rules =
            "// note => ignored\n\n  teh => the\r\nshrug => ¯\\_(ツ)_/¯\nno arrow\n=> nothing\n";
        assert_eq!(
            replace("teh cat shrug", rules).as_deref(),
            Some("the cat ¯\\_(ツ)_/¯")
        );
        assert_eq!(
            replace("dropme arrow", "dropme =>\narrow => a => b\na => b\nb => c").as_deref(),
            Some(" c => c")
        );
        assert_eq!(replace("hello", "foo => bar"), None);
    }

    #[test]
    fn text_replace_rewrites_edits_only_when_asked() {
        let mut addons = Addons {
            text_replace: Some("teh => the".into()),
            ..Addons::default()
        };
        assert_eq!(addons.outgoing("teh edit", true), "teh edit");
        addons.replace_edits = true;
        assert_eq!(addons.outgoing("teh edit", true), "the edit");
        assert!(matches!(
            Addons::default().outgoing("teh", false),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn times_become_timestamps_for_today_or_tomorrow() {
        let morning = at(15, 10, 0);
        assert_eq!(stamp("12:00", morning), Some(stamped(15, 12, 0)));
        assert_eq!(stamp("3:51 pm", morning), Some(stamped(15, 15, 51)));
        assert_eq!(stamp("24:00", morning), Some(stamped(16, 0, 0)));
        let evening = at(15, 20, 0);
        assert_eq!(stamp("3:51", evening), Some(stamped(16, 3, 51)));
        assert_eq!(stamp("12:00 AM", evening), Some(stamped(16, 0, 0)));
        for text in ["0:13PM", "24:01", "25:00", "12:60", "nope", "1:5", "123:00"] {
            assert_eq!(stamp(text, morning), None, "{text}");
        }
        assert_eq!(
            timestamps(
                "at `12:00` or `9:30 PM`, not `25:00` or ```code```",
                morning
            ),
            Some(format!(
                "at {} or {}, not `25:00` or ```code```",
                stamped(15, 12, 0),
                stamped(15, 21, 30)
            ))
        );
        assert_eq!(timestamps("no times here", morning), None);
        let addons = Addons {
            send_timestamps: true,
            ..Addons::default()
        };
        assert_eq!(addons.outgoing_at("`12:00`", true, morning), "`12:00`");
    }

    #[test]
    fn code_blocks_lose_their_shared_indentation() {
        assert_eq!(
            unindent("look:\n```rs\n    fn main() {\n        go();\n    }\n```\nok").as_deref(),
            Some("look:\n```rs\nfn main() {\n    go();\n}\n```\nok")
        );
        assert_eq!(
            unindent("```\n\ta\n\t\tb\n```").as_deref(),
            Some("```\na\n\tb\n```")
        );
        assert_eq!(unindent("no code here"), None);
        assert_eq!(unindent("``` unclosed\n   x"), None);
    }

    #[test]
    fn files_get_new_names_keeping_their_extension_and_spoiler() {
        let same = Addons {
            anonymise: Some(Anonymise::Same("image".into())),
            ..Addons::default()
        };
        assert_eq!(
            same.upload_name("holiday at home.jpg", 0).unwrap(),
            "image.jpg"
        );
        assert_eq!(
            same.upload_name("SPOILER_my face.png", 1).unwrap(),
            "SPOILER_image.png"
        );
        assert_eq!(same.upload_name(".bashrc", 2).unwrap(), "image");
        let random = Addons {
            anonymise: Some(Anonymise::Random),
            ..Addons::default()
        }
        .upload_name("IMG_2024.jpeg", 0)
        .unwrap();
        assert_eq!(random.len(), RANDOM_LENGTH + ".jpeg".len());
        assert!(random.ends_with(".jpeg") && !random.contains("IMG"));
        let time = Addons {
            anonymise: Some(Anonymise::Time),
            ..Addons::default()
        };
        assert!(
            time.upload_name("a.gif", 0)
                .unwrap()
                .trim_end_matches(".gif")
                .parse::<u64>()
                .is_ok()
        );
        assert_eq!(Addons::default().upload_name("a.gif", 0), None);
    }

    #[test]
    fn menu_links_open_translate_and_image_search() {
        let addons = Addons {
            translate: Some("fr".into()),
            image_search: Some(Engine::TinEye),
            ..Addons::default()
        };
        assert_eq!(
            addons.translate_link("hello & bye").unwrap(),
            "https://translate.google.com/?sl=auto&tl=fr&op=translate&text=hello+%26+bye"
        );
        assert!(translate_link("en&x=1", "hi").contains("tl=en&"));
        assert_eq!(addons.translate_link("  "), None);
        assert_eq!(
            addons
                .image_search_link("https://cdn.discordapp.com/a/cat photo.png?ex=1")
                .unwrap(),
            "https://www.tineye.com/search?url=https%3A%2F%2Fcdn.discordapp.com%2Fa%2Fcat+photo.png%3Fex%3D1"
        );
        assert_eq!(addons.image_search_link("file:///home/me/cat.png"), None);
        assert_eq!(Addons::default().translate_link("hi"), None);
    }
}
