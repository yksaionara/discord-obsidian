//! macOS native notifications via `UserNotifications.framework`
//! (`UNUserNotificationCenter`). Loaded dynamically via `dlopen` so no extra
//! crate or link flag is needed, following the same pattern as
//! `crates/voice/src/screen/kit_macos.rs`.
//!
//! Notifications are silent because RustCord plays its own notification sounds.
//! Messages from the same channel share a request identifier and thread
//! identifier so newer messages replace/group cleanly in Notification Center.
#![allow(unsafe_code)]

use super::{Notification, NotificationTarget, TrayAction};
use block2::{DynBlock, RcBlock};
use discord::model::Id;
use dispatch2::DispatchQueue;
use objc2::{
    AnyThread, define_class, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, NSObject, NSObjectProtocol},
};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSArray, NSBundle, NSString};
use std::{
    collections::{HashMap, VecDeque},
    ffi::{CStr, c_char, c_int, c_void},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::Receiver,
    },
};

/// `UNAuthorizationOptions`
const AUTH_BADGE: usize = 1 << 0;
const AUTH_ALERT: usize = 1 << 2;

/// `UNNotificationPresentationOptions` (macOS 11+)
const PRESENT_LIST: usize = 1 << 3;
const PRESENT_BANNER: usize = 1 << 4;

/// Max remembered targets for clicked notifications.
const MAX_TARGETS: usize = 128;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static INIT_DONE: AtomicBool = AtomicBool::new(false);
static AUTH_REQUESTED: AtomicBool = AtomicBool::new(false);
static AUTH_DECIDED: AtomicBool = AtomicBool::new(false);
static AUTH_GRANTED: AtomicBool = AtomicBool::new(false);

static CTX: OnceLock<Mutex<Option<eframe::egui::Context>>> = OnceLock::new();
static TARGETS: OnceLock<Mutex<HashMap<String, Option<NotificationTarget>>>> = OnceLock::new();
static PENDING: OnceLock<Mutex<Vec<Notification>>> = OnceLock::new();
static CLICKS: OnceLock<Mutex<VecDeque<TrayAction>>> = OnceLock::new();
/// Keeps the Objective-C delegate alive forever (UNUserNotificationCenter holds a weak ref).
static DELEGATE_PTR: OnceLock<usize> = OnceLock::new();

fn targets() -> &'static Mutex<HashMap<String, Option<NotificationTarget>>> {
    TARGETS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pending() -> &'static Mutex<Vec<Notification>> {
    PENDING.get_or_init(|| Mutex::new(Vec::new()))
}

fn clicks() -> &'static Mutex<VecDeque<TrayAction>> {
    CLICKS.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn ctx_slot() -> &'static Mutex<Option<eframe::egui::Context>> {
    CTX.get_or_init(|| Mutex::new(None))
}

fn load_framework() -> bool {
    const PATH: &CStr =
        c"/System/Library/Frameworks/UserNotifications.framework/UserNotifications";
    const RTLD_LAZY: c_int = 1;
    const RTLD_GLOBAL: c_int = 8;
    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    }
    static LOADED: OnceLock<bool> = OnceLock::new();
    *LOADED.get_or_init(|| {
        // UNUserNotificationCenter raises an exception outside a bundled .app.
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            log::warn!("notifications: skipped on macOS (not running inside an app bundle)");
            return false;
        }
        let ok = !unsafe { dlopen(PATH.as_ptr(), RTLD_LAZY | RTLD_GLOBAL) }.is_null()
            && AnyClass::get(c"UNUserNotificationCenter").is_some()
            && AnyClass::get(c"UNMutableNotificationContent").is_some()
            && AnyClass::get(c"UNNotificationRequest").is_some();
        if !ok {
            log::warn!("notifications: UserNotifications.framework unavailable");
        }
        ok
    })
}

unsafe fn current_center() -> Option<Retained<AnyObject>> {
    let cls = AnyClass::get(c"UNUserNotificationCenter")?;
    let center: Option<Retained<AnyObject>> =
        unsafe { msg_send![cls, currentNotificationCenter] };
    center
}

fn wake_ui() {
    if let Ok(guard) = ctx_slot().lock() {
        if let Some(ctx) = guard.as_ref() {
            ctx.request_repaint();
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RustCordNotificationDelegate"]
    struct NotifyDelegate;

    unsafe impl NSObjectProtocol for NotifyDelegate {}

    impl NotifyDelegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &AnyObject,
            _notification: &AnyObject,
            handler: &DynBlock<dyn Fn(usize)>,
        ) {
            // Show banner and list entry even when RustCord is focused.
            handler.call((PRESENT_BANNER | PRESENT_LIST,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &AnyObject,
            response: &AnyObject,
            handler: &DynBlock<dyn Fn()>,
        ) {
            let ident: Option<String> = unsafe {
                let notification: *mut AnyObject = msg_send![response, notification];
                if notification.is_null() {
                    None
                } else {
                    let request: *mut AnyObject = msg_send![notification, request];
                    if request.is_null() {
                        None
                    } else {
                        let id: Option<Retained<NSString>> = msg_send![request, identifier];
                        id.map(|s| s.to_string())
                    }
                }
            };
            let target = ident.and_then(|id| {
                targets()
                    .lock()
                    .ok()
                    .and_then(|mut map| map.remove(&id))
                    .flatten()
            });
            if let Ok(mut q) = clicks().lock() {
                q.push_back(TrayAction::Notification(target));
            }
            if let Some(mtm) = objc2::MainThreadMarker::new() {
                let app = NSApplication::sharedApplication(mtm);
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
            }
            wake_ui();
            handler.call(());
        }
    }
);

impl NotifyDelegate {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

fn ensure_setup() {
    if !load_framework() {
        return;
    }
    if INIT_DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    DispatchQueue::main().exec_async(|| {
        let Some(center) = (unsafe { current_center() }) else {
            return;
        };
        let delegate = NotifyDelegate::new();
        let raw = Retained::into_raw(delegate);
        let _ = DELEGATE_PTR.set(raw as usize);
        unsafe {
            let _: () = msg_send![&*center, setDelegate: raw];
        }
        request_auth();
    });
}

fn request_auth() {
    if AUTH_REQUESTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(center) = (unsafe { current_center() }) else {
        AUTH_DECIDED.store(true, Ordering::Release);
        return;
    };
    let options = AUTH_BADGE | AUTH_ALERT;
    let block = RcBlock::new(|granted: Bool, err: *mut AnyObject| {
        let ok = granted.as_bool();
        if !err.is_null() {
            let desc: Retained<NSString> = unsafe { msg_send![err, localizedDescription] };
            log::warn!("notifications: macOS authorization error: {desc}");
        } else {
            log::info!("notifications: macOS authorization granted={ok}");
        }
        AUTH_GRANTED.store(ok, Ordering::Release);
        AUTH_DECIDED.store(true, Ordering::Release);
        if ok {
            let queued = pending()
                .lock()
                .map(|mut q| std::mem::take(&mut *q))
                .unwrap_or_default();
            for n in queued {
                deliver(n);
            }
        } else if let Ok(mut q) = pending().lock() {
            q.clear();
        }
    });
    unsafe {
        let _: () = msg_send![
            &*center,
            requestAuthorizationWithOptions: options,
            completionHandler: &*block
        ];
    }
}

fn deliver(n: Notification) {
    let Some(center) = (unsafe { current_center() }) else {
        return;
    };
    let Some(content_cls) = AnyClass::get(c"UNMutableNotificationContent") else {
        return;
    };
    let Some(request_cls) = AnyClass::get(c"UNNotificationRequest") else {
        return;
    };

    let channel_id = n.target.map(|t| t.channel);
    let identifier = channel_id.map_or_else(
        || format!("rustcord-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed)),
        |c| c.to_string(),
    );

    if let Ok(mut map) = targets().lock() {
        if map.len() >= MAX_TARGETS {
            map.clear();
        }
        map.insert(identifier.clone(), n.target);
    }

    let title = NSString::from_str(&n.title);
    let body = NSString::from_str(&n.text);
    let id_ns = NSString::from_str(&identifier);
    let subtitle = n.place.as_deref().map(NSString::from_str);
    let thread = channel_id.map(|c| NSString::from_str(&c.to_string()));

    unsafe {
        let content: Option<Retained<AnyObject>> = msg_send![content_cls, new];
        let Some(content) = content else { return };
        let _: () = msg_send![&*content, setTitle: &*title];
        if let Some(sub) = subtitle.as_deref() {
            let _: () = msg_send![&*content, setSubtitle: sub];
        }
        let _: () = msg_send![&*content, setBody: &*body];
        if let Some(th) = thread.as_deref() {
            let _: () = msg_send![&*content, setThreadIdentifier: th];
        }
        let nil_obj: *const AnyObject = std::ptr::null();
        let _: () = msg_send![&*content, setSound: nil_obj];

        let request: Option<Retained<AnyObject>> = msg_send![
            request_cls,
            requestWithIdentifier: &*id_ns,
            content: &*content,
            trigger: nil_obj
        ];
        let Some(request) = request else { return };

        let completion = RcBlock::new(|err: *mut AnyObject| {
            if !err.is_null() {
                let desc: Retained<NSString> = msg_send![err, localizedDescription];
                log::warn!("notifications: failed to show macOS notification: {desc}");
            }
        });
        let _: () = msg_send![
            &*center,
            addNotificationRequest: &*request,
            withCompletionHandler: &*completion
        ];
    }
}

pub fn start(ctx: eframe::egui::Context) -> Option<Receiver<TrayAction>> {
    if let Ok(mut guard) = ctx_slot().lock() {
        *guard = Some(ctx);
    }
    ensure_setup();
    None
}

pub fn notify(n: Notification) {
    ensure_setup();
    if !load_framework() {
        return;
    }
    if !AUTH_DECIDED.load(Ordering::Acquire) {
        if let Ok(mut q) = pending().lock() {
            if q.len() < 16 {
                q.push(n);
            }
        }
        return;
    }
    if !AUTH_GRANTED.load(Ordering::Acquire) {
        return;
    }
    DispatchQueue::main().exec_async(move || deliver(n));
}

/// The ones that still wait for the person's permission go too: they would
/// come up under the next account.
pub fn clear_notifications() {
    if let Ok(mut q) = pending().lock() {
        q.clear();
    }
    if !load_framework() {
        return;
    }
    if let Ok(mut map) = targets().lock() {
        map.clear();
    }
    DispatchQueue::main().exec_async(|| {
        let Some(center) = (unsafe { current_center() }) else {
            return;
        };
        unsafe {
            let _: () = msg_send![&*center, removeAllDeliveredNotifications];
            let _: () = msg_send![&*center, removeAllPendingNotificationRequests];
        }
    });
}

pub fn close_notification(channel: Id) {
    if let Ok(mut q) = pending().lock() {
        q.retain(|n| n.target.is_none_or(|t| t.channel != channel));
    }
    if !load_framework() {
        return;
    }
    let key = channel.to_string();
    if let Ok(mut map) = targets().lock() {
        map.remove(&key);
    }
    DispatchQueue::main().exec_async(move || {
        let Some(center) = (unsafe { current_center() }) else {
            return;
        };
        let ns = NSString::from_str(&key);
        let ids = NSArray::from_slice(&[&*ns]);
        unsafe {
            let _: () = msg_send![&*center, removeDeliveredNotificationsWithIdentifiers: &*ids];
        }
    });
}

pub fn take_notification_clicks() -> Vec<TrayAction> {
    clicks()
        .lock()
        .map(|mut q| q.drain(..).collect())
        .unwrap_or_default()
}
