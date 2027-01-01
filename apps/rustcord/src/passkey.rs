//! Passkeys and security keys, for Discord's "verify it's you"
//! (`ui/verify.rs`). Windows' own window asks for the finger, the PIN, the
//! key or the phone and signs what Discord wants signed; RustCord passes the
//! answer on. macOS lets only an app of the website's own maker ask for its
//! passkeys, and Linux has nothing of the kind: the page offers the other
//! ways there.

use std::sync::mpsc::Receiver;

/// Where passkeys are for, and what Discord checks that they were asked for by.
#[cfg(any(windows, test))]
const ORIGIN: &str = "https://discord.com";

/// Windows is asking for one.
pub struct Asked(Receiver<Result<String, String>>);

impl Asked {
    /// The answer for Discord, once there is one.
    pub fn answer(&self) -> Option<Result<String, String>> {
        use std::sync::mpsc::TryRecvError;
        match self.0.try_recv() {
            Ok(answer) => Some(answer),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("it ended without an answer".into())),
        }
    }
}

/// Whether this system can ask for a passkey of Discord's.
pub fn available() -> bool {
    #[cfg(windows)]
    return win::api().is_some();
    #[cfg(not(windows))]
    false
}

/// Ask for a passkey that signs `challenge` (as Discord gives it: a browser's
/// options for `navigator.credentials.get`, as JSON), over the window `main`.
pub fn ask(challenge: &str, main: isize) -> Asked {
    let (tell, answer) = std::sync::mpsc::channel();
    #[cfg(windows)]
    {
        let options = Options::read(challenge);
        // (It takes as long as the person does.)
        std::thread::spawn(move || {
            let signed = options.and_then(|options| win::sign(&options, main));
            let _ = tell.send(signed);
        });
    }
    #[cfg(not(windows))]
    {
        let _ = (challenge, main);
        let _ = tell.send(Err("not on this system".into()));
    }
    Asked(answer)
}

/// What Discord wants signed, and by which keys.
#[cfg(any(windows, test))]
#[derive(Debug, PartialEq)]
struct Options {
    /// What gets signed: the challenge, and who asked for it.
    client_data: String,
    site: String,
    timeout: u32,
    /// "required", "preferred" or "discouraged": a PIN, a finger or a face.
    verification: String,
    /// The account's passkeys: their ids, and where each can be reached.
    keys: Vec<(Vec<u8>, Vec<String>)>,
}

#[cfg(any(windows, test))]
impl Options {
    fn read(challenge: &str) -> Result<Self, String> {
        let v: serde_json::Value = serde_json::from_str(challenge)
            .map_err(|e| format!("Discord's challenge can't be read: {e}"))?;
        let v = &v["publicKey"];
        let challenge = v["challenge"]
            .as_str()
            .ok_or("Discord's challenge is missing")?;
        // (Written into the JSON below as it is.)
        if !challenge
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("Discord's challenge isn't base64".into());
        }
        let key = |key: &serde_json::Value| {
            let transports = key["transports"].as_array().into_iter().flatten();
            let transports = transports
                .filter_map(|t| t.as_str().map(String::from))
                .collect();
            Some((unbase64(key["id"].as_str()?)?, transports))
        };
        Ok(Self {
            // (Its fields in the order every browser writes them.)
            client_data: format!(
                r#"{{"type":"webauthn.get","challenge":"{challenge}","origin":"{ORIGIN}","crossOrigin":false}}"#
            ),
            site: v["rpId"].as_str().unwrap_or("discord.com").to_string(),
            timeout: v["timeout"]
                .as_u64()
                .map_or(300_000, |ms| ms.clamp(10_000, 600_000) as u32),
            verification: v["userVerification"]
                .as_str()
                .unwrap_or("preferred")
                .to_string(),
            keys: v["allowCredentials"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(key)
                .collect(),
        })
    }
}

#[cfg(any(windows, test))]
fn base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(any(windows, test))]
fn unbase64(text: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .ok()
}

/// A signature, and what came with it.
#[cfg(any(windows, test))]
struct Signed {
    key: Vec<u8>,
    data: Vec<u8>,
    signature: Vec<u8>,
    user: Vec<u8>,
    /// The key is this PC's own.
    here: bool,
}

#[cfg(any(windows, test))]
impl Signed {
    /// As a browser gives it to a page (and Discord's client to Discord).
    fn answer(&self, options: &Options) -> String {
        let id = base64(&self.key);
        let user = (!self.user.is_empty()).then(|| base64(&self.user));
        serde_json::json!({
            "type": "public-key",
            "id": id,
            "rawId": id,
            "authenticatorAttachment": if self.here { "platform" } else { "cross-platform" },
            "response": {
                "clientDataJSON": base64(options.client_data.as_bytes()),
                "authenticatorData": base64(&self.data),
                "signature": base64(&self.signature),
                "userHandle": user,
            },
            "clientExtensionResults": {},
        })
        .to_string()
    }
}

#[cfg(windows)]
mod win {
    use super::{Options, Signed};
    use std::sync::OnceLock;
    use windows_sys::core::{HRESULT, PCWSTR};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Networking::WindowsWebServices as web;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };

    type Sign = unsafe extern "system" fn(
        HWND,
        PCWSTR,
        *const web::WEBAUTHN_CLIENT_DATA,
        *const web::WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS,
        *mut *mut web::WEBAUTHN_ASSERTION,
    ) -> HRESULT;
    type Free = unsafe extern "system" fn(*const web::WEBAUTHN_ASSERTION);

    pub struct Api {
        sign: Sign,
        free: Free,
    }

    /// Windows 10 has it since 1903: looked for as it's needed, so that
    /// RustCord starts without it.
    pub fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            // SAFETY: a system library, from Windows' own folder; it is never
            // unloaded, and the two functions have the types webauthn.h gives
            // them.
            unsafe {
                let library = LoadLibraryExW(
                    windows_sys::core::w!("webauthn.dll"),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                );
                if library.is_null() {
                    return None;
                }
                let sign = GetProcAddress(
                    library,
                    c"WebAuthNAuthenticatorGetAssertion".as_ptr().cast(),
                )?;
                let free = GetProcAddress(library, c"WebAuthNFreeAssertion".as_ptr().cast())?;
                Some(Api {
                    sign: std::mem::transmute::<unsafe extern "system" fn() -> isize, Sign>(sign),
                    free: std::mem::transmute::<unsafe extern "system" fn() -> isize, Free>(free),
                })
            }
        })
        .as_ref()
    }

    /// How a key can be reached, as Windows writes it down.
    pub fn transports(names: &[String]) -> u32 {
        let bit = |name: &String| match name.as_str() {
            "usb" => web::WEBAUTHN_CTAP_TRANSPORT_USB,
            "nfc" => web::WEBAUTHN_CTAP_TRANSPORT_NFC,
            "ble" => web::WEBAUTHN_CTAP_TRANSPORT_BLE,
            "internal" => web::WEBAUTHN_CTAP_TRANSPORT_INTERNAL,
            "hybrid" => web::WEBAUTHN_CTAP_TRANSPORT_HYBRID,
            _ => 0,
        };
        names.iter().map(bit).fold(0, |all, bit| all | bit)
    }

    pub fn sign(options: &Options, main: isize) -> Result<String, String> {
        let api = api().ok_or("Windows has no passkeys here")?;
        let site: Vec<u16> = options.site.encode_utf16().chain([0]).collect();
        let mut data = options.client_data.clone().into_bytes();
        let client = web::WEBAUTHN_CLIENT_DATA {
            dwVersion: web::WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cbClientDataJSON: data.len() as u32,
            pbClientDataJSON: data.as_mut_ptr(),
            pwszHashAlgId: web::WEBAUTHN_HASH_ALGORITHM_SHA_256,
        };
        let mut ids: Vec<Vec<u8>> = options.keys.iter().map(|(id, _)| id.clone()).collect();
        let mut keys: Vec<web::WEBAUTHN_CREDENTIAL_EX> = ids
            .iter_mut()
            .zip(&options.keys)
            .map(|(id, (_, names))| web::WEBAUTHN_CREDENTIAL_EX {
                dwVersion: web::WEBAUTHN_CREDENTIAL_EX_CURRENT_VERSION,
                cbId: id.len() as u32,
                pbId: id.as_mut_ptr(),
                pwszCredentialType: web::WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
                dwTransports: transports(names),
            })
            .collect();
        let mut each: Vec<*mut web::WEBAUTHN_CREDENTIAL_EX> =
            keys.iter_mut().map(|key| key as *mut _).collect();
        let mut list = web::WEBAUTHN_CREDENTIAL_LIST {
            cCredentials: each.len() as u32,
            ppCredentials: each.as_mut_ptr(),
        };
        // SAFETY: every field of it may be zero or null; the version says how
        // many of them Windows looks at (up to the list of keys).
        let mut ask: web::WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS =
            unsafe { std::mem::zeroed() };
        ask.dwVersion = web::WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_4;
        ask.dwTimeoutMilliseconds = options.timeout;
        ask.dwAuthenticatorAttachment = web::WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY;
        ask.dwUserVerificationRequirement = match options.verification.as_str() {
            "required" => web::WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
            "discouraged" => web::WEBAUTHN_USER_VERIFICATION_REQUIREMENT_DISCOURAGED,
            _ => web::WEBAUTHN_USER_VERIFICATION_REQUIREMENT_PREFERRED,
        };
        if !each.is_empty() {
            ask.pAllowCredentialList = &mut list;
        }
        let mut signed: *mut web::WEBAUTHN_ASSERTION = std::ptr::null_mut();
        // SAFETY: everything pointed to lives until the call returns, which
        // is when the person is done with Windows' window.
        let result = unsafe { (api.sign)(main as HWND, site.as_ptr(), &client, &ask, &mut signed) };
        if result < 0 || signed.is_null() {
            return Err(format!("Windows said {:#010x}", result as u32));
        }
        // SAFETY: Windows filled it in, and it is freed once it is copied.
        let answer = unsafe {
            let got = &*signed;
            let bytes = |at: *mut u8, n: u32| {
                if at.is_null() {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(at, n as usize).to_vec()
                }
            };
            let answer = Signed {
                key: bytes(got.Credential.pbId, got.Credential.cbId),
                data: bytes(got.pbAuthenticatorData, got.cbAuthenticatorData),
                signature: bytes(got.pbSignature, got.cbSignature),
                user: bytes(got.pbUserId, got.cbUserId),
                // (The field is there since version 4 of the answer.)
                here: got.dwVersion >= web::WEBAUTHN_ASSERTION_VERSION_4
                    && got.dwUsedTransport == web::WEBAUTHN_CTAP_TRANSPORT_INTERNAL,
            };
            (api.free)(signed);
            answer
        };
        Ok(answer.answer(options))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHALLENGE: &str = r#"{"publicKey":{"challenge":"c2lnbiB0aGlz","timeout":60000,"rpId":"discord.com","allowCredentials":[{"type":"public-key","id":"AQID","transports":["usb","hybrid"]},{"id":"_-8"}],"userVerification":"required"}}"#;

    #[test]
    fn discords_challenge_is_what_gets_signed() {
        let options = Options::read(CHALLENGE).unwrap();
        assert_eq!(
            options.client_data,
            r#"{"type":"webauthn.get","challenge":"c2lnbiB0aGlz","origin":"https://discord.com","crossOrigin":false}"#
        );
        assert_eq!(
            (
                options.site.as_str(),
                options.timeout,
                options.verification.as_str()
            ),
            ("discord.com", 60_000, "required")
        );
        assert_eq!(
            options.keys,
            [
                (vec![1, 2, 3], vec!["usb".to_string(), "hybrid".into()]),
                (vec![0xff, 0xef], vec![])
            ]
        );
        assert!(Options::read("{}").is_err() && Options::read("not json").is_err());
        assert!(Options::read(r#"{"publicKey":{"challenge":"a\",\"origin\":\"x"}}"#).is_err());
    }

    #[test]
    fn the_answer_is_a_browsers() {
        let options = Options::read(CHALLENGE).unwrap();
        let signed = Signed {
            key: vec![1, 2, 3],
            data: vec![0xff],
            signature: vec![0xfe, 0xff],
            user: vec![],
            here: true,
        };
        let v: serde_json::Value = serde_json::from_str(&signed.answer(&options)).unwrap();
        assert_eq!(
            (v["id"].as_str(), v["rawId"].as_str(), v["type"].as_str()),
            (Some("AQID"), Some("AQID"), Some("public-key"))
        );
        assert_eq!(
            (
                v["authenticatorAttachment"].as_str(),
                v["response"]["signature"].as_str()
            ),
            (Some("platform"), Some("_v8"))
        );
        assert!(v["response"]["userHandle"].is_null() && v["clientExtensionResults"].is_object());
        assert_eq!(
            unbase64(v["response"]["clientDataJSON"].as_str().unwrap()).unwrap(),
            options.client_data.as_bytes()
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_key_says_how_it_can_be_reached() {
        let names = ["usb", "internal", "hybrid", "smoke-signal"].map(String::from);
        assert_eq!(super::win::transports(&names), 1 | 0x10 | 0x20);
    }
}
