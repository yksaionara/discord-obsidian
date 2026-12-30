//! Windows' own notifications: the sender's picture in a circle, the message,
//! a box to answer in, "Mark As Read" and your favourite reaction, under
//! RustCord's name and icon. What's picked on one is heard only while
//! RustCord runs, so they go when it quits. Where Windows doesn't take them,
//! the tray icon's simpler ones are shown instead (tray.rs).

use super::{MessagePick, Notification, NotificationTarget, Offers, TrayAction};
use discord::model::Id;
use std::collections::HashMap;
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use windows::core::{IInspectable, Interface, HSTRING};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::{IPropertyValue, TypedEventHandler};
use windows::UI::Notifications::{NotificationSetting, ToastActivatedEventArgs, ToastDismissalReason, ToastDismissedEventArgs, ToastFailedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier};

/// Windows groups the ones of a group and tag: a newer message in a
/// conversation takes the place of the one before, as Discord's do.
const GROUP: &str = "RustCord";
/// The most kept for a click: Windows' own list holds about as many.
const MAX_SHOWN: usize = 64;
/// How wide the sender's picture is saved (48 px at 200 %).
const PICTURE: u32 = 96;
/// What those files' names start with.
const SENDER: &str = "sender-";

/// A notification Windows shows or lists: what's picked on it is heard for
/// as long as it's kept.
struct Shown {
    toast: ToastNotification,
    channel: Option<Id>,
    number: u64,
}

/// By tag.
static SHOWN: Mutex<Option<HashMap<String, Shown>>> = Mutex::new(None);
static NUMBER: AtomicU64 = AtomicU64::new(0);
/// Windows refused one: the tray icon's from now on.
static REFUSED: AtomicBool = AtomicBool::new(false);
/// RustCord showed one since it started.
static USED: AtomicBool = AtomicBool::new(false);
/// The app icon Windows was last given for them.
static ICON: Mutex<Option<&'static str>> = Mutex::new(None);

fn shown() -> MutexGuard<'static, Option<HashMap<String, Shown>>> {
    SHOWN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether this is a test window, whose notifications are its own.
fn test_window() -> bool {
    std::env::var_os("RUSTCORD_KEEP_OTHERS").is_some()
}

/// The name Windows knows them by (an AppUserModelID).
fn app_id() -> &'static str {
    if test_window() { "RustCord.Test" } else { "RustCord" }
}

/// Where their pictures are: files, as Windows takes no others from a
/// program like RustCord.
fn folder() -> Option<PathBuf> {
    let name = if test_window() { "notifications-test" } else { "notifications" };
    Some(crate::paths::cache_dir()?.join(name))
}

fn notifier() -> windows::core::Result<ToastNotifier> {
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id()))
}

/// Show `n` with `picture` beside it. False when Windows takes none from
/// RustCord. `stale`: the account it came for left.
pub(super) fn show(n: &Notification, picture: Option<&image::DynamicImage>, stale: &dyn Fn() -> bool) -> bool {
    if REFUSED.load(Ordering::Relaxed) {
        return false;
    }
    match try_show(n, picture, stale) {
        Ok(()) => true,
        Err(e) => {
            refused(&e.message());
            false
        }
    }
}

fn refused(why: &str) {
    if !REFUSED.swap(true, Ordering::Relaxed) {
        log::warn!("notifications: Windows doesn't take RustCord's own ({why}); showing the tray icon's");
    }
}

fn try_show(n: &Notification, picture: Option<&image::DynamicImage>, stale: &dyn Fn() -> bool) -> windows::core::Result<()> {
    register();
    let notifier = notifier()?;
    // Switched off in Windows' settings, for RustCord or for every program.
    // (A name Windows hasn't seen yet has no setting: that's an error here.)
    if notifier.Setting().is_ok_and(|s| s != NotificationSetting::Enabled) {
        return Ok(());
    }
    if !USED.swap(true, Ordering::Relaxed) {
        // (See `forget_left_behind`; one without a picture leaves no file.)
        forget_all();
    }
    let picture = picture.and_then(|p| saved(n.avatar.as_deref()?, p));
    let document = XmlDocument::new()?;
    document.LoadXml(&HSTRING::from(xml(n, picture.as_deref())))?;
    let toast = ToastNotification::CreateToastNotification(&document)?;
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let channel = n.target.map(|t| t.channel);
    let tag = channel.map_or_else(|| format!("n{number}"), |c| c.to_string());
    toast.SetTag(&HSTRING::from(&tag))?;
    toast.SetGroup(&HSTRING::from(GROUP))?;
    // (After a restart no one hears a click on it.)
    let _ = toast.SetExpiresOnReboot(true);

    let (target, offers) = (n.target, n.offers.clone());
    toast.Activated(&TypedEventHandler::new(move |_: &Option<ToastNotification>, args: &Option<IInspectable>| {
        let (what, answer) = args.as_ref().and_then(|a| a.cast::<ToastActivatedEventArgs>().ok()).map_or_else(Default::default, |a| (a.Arguments().unwrap_or_default().to_string(), typed(&a)));
        super::win::send(picked(&what, answer, target, offers.as_ref()));
        Ok(())
    }))?;
    let gone = tag.clone();
    toast.Dismissed(&TypedEventHandler::new(move |_: &Option<ToastNotification>, args: &Option<ToastDismissedEventArgs>| {
        // (One whose time on screen is up goes to Windows' list, where it
        // can still be clicked.)
        if args.as_ref().and_then(|a| a.Reason().ok()) == Some(ToastDismissalReason::UserCanceled) {
            if let Some(all) = shown().as_mut() {
                if all.get(&gone).is_some_and(|s| s.number == number) {
                    all.remove(&gone);
                }
            }
        }
        Ok(())
    }))?;
    let again = n.clone();
    toast.Failed(&TypedEventHandler::new(move |_: &Option<ToastNotification>, args: &Option<ToastFailedEventArgs>| {
        refused(&args.as_ref().and_then(|a| a.ErrorCode().ok()).map_or_else(|| "no reason given".into(), |c| format!("{:#010x}", c.0)));
        super::win::notify(again.clone());
        Ok(())
    }))?;

    notifier.Show(&toast)?;
    {
        let mut all = shown();
        let all = all.get_or_insert_with(Default::default);
        all.insert(tag, Shown { toast, channel, number });
        if all.len() > MAX_SHOWN {
            if let Some(oldest) = all.iter().min_by_key(|(_, s)| s.number).map(|(tag, _)| tag.clone()) {
                all.remove(&oldest);
            }
        }
    }
    // The account left while it was being put up.
    if stale() {
        clear();
    }
    Ok(())
}

/// What was typed into its box.
fn typed(args: &ToastActivatedEventArgs) -> Option<String> {
    let value = args.UserInput().ok()?.Lookup(&HSTRING::from("answer")).ok()?;
    Some(value.cast::<IPropertyValue>().ok()?.GetString().ok()?.to_string())
}

/// What picking `what` on it (an `arguments` of [`xml`]) asks for.
fn picked(what: &str, answer: Option<String>, target: Option<NotificationTarget>, offers: Option<&Offers>) -> TrayAction {
    let open = TrayAction::Notification(target);
    let (Some(target), Some(offers)) = (target, offers) else { return open };
    let pick = match what {
        "read" => MessagePick::Read,
        "react" => match &offers.react {
            Some(emoji) => MessagePick::React(emoji.clone()),
            None => return open,
        },
        "answer" => match answer.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            Some(text) => MessagePick::Reply(text.to_string()),
            None => return open,
        },
        _ => return open,
    };
    TrayAction::Message { target, message: offers.message, pick }
}

/// The notifications about `channel` go: it's read.
pub(super) fn close(channel: Id) {
    let gone: Vec<(String, Shown)> = match shown().as_mut() {
        Some(all) => {
            let tags: Vec<String> = all.iter().filter(|(_, s)| s.channel == Some(channel)).map(|(tag, _)| tag.clone()).collect();
            tags.into_iter().filter_map(|tag| all.remove_entry(&tag)).collect()
        }
        None => return,
    };
    if gone.is_empty() {
        return;
    }
    let (notifier, history) = (notifier(), ToastNotificationManager::History());
    for (tag, s) in gone {
        if let Ok(n) = &notifier {
            let _ = n.Hide(&s.toast);
        }
        if let Ok(h) = &history {
            let _ = h.RemoveGroupedTagWithId(&HSTRING::from(tag), &HSTRING::from(GROUP), &HSTRING::from(app_id()));
        }
    }
}

/// Every one goes: the account left, or RustCord quits.
pub(super) fn clear() {
    if !USED.load(Ordering::Relaxed) {
        return;
    }
    let gone = shown().take();
    if let Ok(n) = notifier() {
        for s in gone.into_iter().flat_map(HashMap::into_values) {
            let _ = n.Hide(&s.toast);
        }
    }
    forget_all();
}

/// RustCord starts: what one that crashed left behind goes, as nobody hears
/// a click on it.
pub(super) fn forget_left_behind() {
    if !pictures().is_empty() {
        forget_all();
    }
}

/// The senders' pictures, deleted along with their notifications.
fn pictures() -> Vec<PathBuf> {
    let files = folder().and_then(|f| std::fs::read_dir(f).ok()).into_iter().flatten().flatten();
    files.filter(|f| f.file_name().to_string_lossy().starts_with(SENDER)).map(|f| f.path()).collect()
}

/// Windows' list of them is emptied, and their pictures are deleted.
fn forget_all() {
    if let Ok(h) = ToastNotificationManager::History() {
        let _ = h.ClearWithId(&HSTRING::from(app_id()));
    }
    for file in pictures() {
        let _ = std::fs::remove_file(file);
    }
}

/// The sender's `picture` (from `address`) in a file.
fn saved(address: &str, picture: &image::DynamicImage) -> Option<PathBuf> {
    let mut h = std::hash::DefaultHasher::new();
    address.hash(&mut h);
    let file = folder()?.join(format!("{SENDER}{:016x}.png", h.finish()));
    if !file.exists() {
        save(&file, picture, PICTURE)?;
    }
    Some(file)
}

fn save(file: &Path, picture: &image::DynamicImage, size: u32) -> Option<()> {
    std::fs::create_dir_all(file.parent()?).ok()?;
    let small = picture.resize_to_fill(size, size, image::imageops::FilterType::Triangle).to_rgba8();
    small.save_with_format(file, image::ImageFormat::Png).map_err(|e| log::warn!("notifications: couldn't save a picture: {e}")).ok()
}

/// Tell Windows the name and icon they're shown under. (In the registry, for
/// this Windows user; the setup's uninstall takes it out again.)
fn register() {
    use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    let icon = super::win::app_icon();
    let mut given = ICON.lock().unwrap_or_else(PoisonError::into_inner);
    if *given == Some(icon.id) {
        return;
    }
    *given = Some(icon.id);
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(&format!("Software\\Classes\\AppUserModelId\\{}", app_id()));
    let write = |name: &str, value: &str| {
        let (name, value) = (wide(name), wide(value));
        // SAFETY: NUL-terminated names; `value` is a NUL-terminated string
        // of `len * 2` bytes, as REG_SZ wants.
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, value.as_ptr().cast(), (value.len() * 2) as u32) == 0 }
    };
    let mut ok = write("DisplayName", crate::APP_NAME);
    // (A file of its own per icon: Windows keeps what it once read.)
    if let Some(file) = folder().map(|f| f.join(format!("app-{}.png", icon.id))) {
        if file.exists() || image::load_from_memory(icon.bytes).ok().and_then(|p| save(&file, &p, 64)).is_some() {
            ok &= write("IconUri", &file.to_string_lossy());
        }
    }
    if !ok {
        log::warn!("notifications: couldn't tell Windows RustCord's name and icon for them");
    }
}

/// The notification as Windows wants it written.
fn xml(n: &Notification, picture: Option<&Path>) -> String {
    let tr = crate::i18n::tr;
    let mut x = String::from("<toast launch=\"open\">");
    if let (Some(t), Some(place)) = (n.target, &n.place) {
        let _ = write!(x, "<header id=\"{}\" title=\"{}\" arguments=\"open\"/>", t.channel, escaped(place, 80, false));
    }
    x.push_str("<visual><binding template=\"ToastGeneric\">");
    if let Some(address) = picture.and_then(|p| url::Url::from_file_path(p).ok()) {
        let _ = write!(x, "<image placement=\"appLogoOverride\" hint-crop=\"circle\" src=\"{}\"/>", escaped(address.as_str(), usize::MAX, false));
    }
    let _ = write!(x, "<text hint-maxLines=\"1\">{}</text>", escaped(&n.title, 100, false));
    if !n.text.trim().is_empty() {
        let _ = write!(x, "<text>{}</text>", escaped(&n.text, 400, true));
    }
    x.push_str("</binding></visual>");
    if let Some(offers) = &n.offers {
        x.push_str("<actions>");
        if offers.reply {
            let _ = write!(x, "<input id=\"answer\" type=\"text\" placeHolderContent=\"{}\"/>", escaped(tr("Send Message"), 80, false));
            let _ = write!(x, "<action content=\"{}\" arguments=\"answer\" hint-inputId=\"answer\"/>", escaped(tr("Send"), 40, false));
        }
        let _ = write!(x, "<action content=\"{}\" arguments=\"read\"/>", escaped(tr("Mark As Read"), 60, false));
        if let Some(emoji) = &offers.react {
            let _ = write!(x, "<action content=\"{}\" arguments=\"react\"/>", escaped(emoji, 40, false));
        }
        x.push_str("</actions>");
    }
    // (RustCord plays its own sound.)
    x.push_str("<audio silent=\"true\"/></toast>");
    x
}

/// `text` as XML takes it, at most `max` characters: its own signs escaped,
/// the characters XML has no place for left out. `lines`: it keeps its line
/// breaks.
fn escaped(text: &str, max: usize, lines: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut left = max;
    for c in text.chars() {
        let c = match c {
            '\n' if lines => c,
            '\n' | '\t' => ' ',
            '\u{fffe}' | '\u{ffff}' => continue,
            c if c.is_control() => continue,
            c => c,
        };
        if left == 0 {
            out.push('…');
            break;
        }
        left -= 1;
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(title: &str, place: Option<&str>, text: &str, offers: Offers) -> Notification {
        let target = NotificationTarget { account: Some(Id(1)), guild: place.map(|_| Id(10)), channel: Id(12) };
        Notification { title: title.into(), place: place.map(Into::into), text: text.into(), avatar: None, target: Some(target), offers: Some(offers) }
    }

    fn offers(reply: bool, react: Option<&str>) -> Offers {
        Offers { message: Id(99), reply, react: react.map(Into::into) }
    }

    /// Windows' own reader takes it, whatever people wrote.
    #[test]
    fn windows_reads_what_people_wrote() {
        let n = message("A & B <3 \"C\"", Some("#a & b, <Server>"), "one\ntwo \u{1} \u{fffe} it's </text>", offers(true, Some("😭")));
        let file = std::env::temp_dir().join("a picture ü.png");
        let written = xml(&n, Some(&file));
        let document = XmlDocument::new().expect("a document");
        document.LoadXml(&HSTRING::from(&written)).unwrap_or_else(|e| panic!("{e}: {written}"));
        let texts = document.GetElementsByTagName(&HSTRING::from("text")).expect("texts");
        let text = |i| texts.Item(i).and_then(|t| t.InnerText()).expect("a text").to_string();
        assert_eq!((texts.Length().unwrap_or_default(), text(0), text(1)), (2, "A & B <3 \"C\"".to_string(), "one\ntwo   it's </text>".to_string()));
        let actions = document.GetElementsByTagName(&HSTRING::from("action")).expect("actions");
        assert_eq!(actions.Length().unwrap_or_default(), 3, "Send, Mark As Read, the reaction");
        assert!(ToastNotification::CreateToastNotification(&document).is_ok());
    }

    #[test]
    fn a_place_you_only_read_has_no_box_to_answer_in() {
        let written = xml(&message("Ferris", Some("#news, Rust"), "hi", offers(false, None)), None);
        assert!(!written.contains("<input") && !written.contains("\"react\"") && written.contains("arguments=\"read\""), "{written}");
        // A direct message says who it's from once.
        assert!(written.contains("<header") && !xml(&message("Ferris", None, "hi", offers(true, None)), None).contains("<header"));
        // One that isn't about a message is only opened.
        let plain = xml(&Notification { title: "RustCord".into(), text: "Notifications are on.".into(), ..Default::default() }, None);
        assert!(!plain.contains("<actions>") && !plain.contains("<header"), "{plain}");
    }

    #[test]
    fn long_texts_are_cut_and_only_the_message_keeps_its_lines() {
        assert_eq!(escaped("abcdef", 3, false), "abc…");
        assert_eq!(escaped("abc", 3, false), "abc");
        assert_eq!((escaped("a\nb", 9, false), escaped("a\nb", 9, true)), ("a b".into(), "a\nb".into()));
    }

    #[test]
    fn what_is_picked_reaches_the_message() {
        let target = NotificationTarget { account: Some(Id(1)), guild: None, channel: Id(12) };
        let all = offers(true, Some("😭"));
        let pick = |what: &str, answer: Option<&str>| picked(what, answer.map(Into::into), Some(target), Some(&all));
        let on = |pick| TrayAction::Message { target, message: Id(99), pick };
        assert_eq!(pick("answer", Some("  on my way ")), on(MessagePick::Reply("on my way".into())));
        assert_eq!(pick("read", None), on(MessagePick::Read));
        assert_eq!(pick("react", None), on(MessagePick::React("😭".into())));
        // Nothing typed, or a click on the message itself: the chat opens.
        assert_eq!(pick("answer", Some(" ")), TrayAction::Notification(Some(target)));
        assert_eq!(pick("open", None), TrayAction::Notification(Some(target)));
        assert_eq!(picked("read", None, None, None), TrayAction::Notification(None));
    }
}
