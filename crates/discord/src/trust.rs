//! Whom RustCord's connections believe: the public certificate authorities it
//! comes with (Mozilla's list), and those this PC trusts besides, as every
//! browser does. An antivirus, a VPN or a company's proxy that looks into
//! encrypted traffic adds one of its own to the system's list. Without it
//! nothing loaded on such a PC: "CERTIFICATE_VERIFY_FAILED" (#641).

use rustls::pki_types::CertificateDer;
use std::collections::HashSet;
use std::sync::OnceLock;

/// The certificates this PC trusts that aren't on the public list. Read from
/// the system once.
pub fn local() -> &'static [CertificateDer<'static>] {
    static LOCAL: OnceLock<Vec<CertificateDer<'static>>> = OnceLock::new();
    LOCAL.get_or_init(|| {
        let began = std::time::Instant::now();
        let system = rustls_native_certs::load_native_certs();
        for error in &system.errors {
            log::info!("certificates: {error}");
        }
        let own = besides_public(system.certs);
        log::info!("certificates: {} of this PC's own are trusted too ({} ms)", own.len(), began.elapsed().as_millis());
        own
    })
}

/// Those of `system` that the public list hasn't got, and that can be read
/// (a client refuses to be made with one that can't).
fn besides_public(system: Vec<CertificateDer<'static>>) -> Vec<CertificateDer<'static>> {
    let mut seen: HashSet<Vec<u8>> = webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().map(|c| c.to_vec()).collect();
    let mut trial = rustls::RootCertStore::empty();
    system.into_iter().filter(|c| seen.insert(c.to_vec()) && trial.add(c.clone()).is_ok()).collect()
}

/// A client for everything that isn't Discord's API: to be told the rest.
pub fn client() -> reqwest::ClientBuilder {
    local().iter().filter_map(|c| reqwest::Certificate::from_der(c).ok()).fold(reqwest::Client::builder(), |b, c| b.add_root_certificate(c))
}

/// One file or page, asked for on a connection of its own.
pub async fn get(url: &str) -> reqwest::Result<reqwest::Response> {
    client().build()?.get(url).send().await
}

/// The same for the browser-like client; none if the public list will do.
pub(crate) fn store() -> Option<wreq::tls::trust::CertStore> {
    static STORE: OnceLock<Option<wreq::tls::trust::CertStore>> = OnceLock::new();
    let own = || {
        let own = local();
        let all = webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().chain(own).map(|c| c.as_ref());
        (!own.is_empty()).then(|| wreq::tls::trust::CertStore::from_der_certs(all).ok()).flatten()
    };
    STORE.get_or_init(own).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_public_list_lacks_is_added() {
        let public = webpki_root_certs::TLS_SERVER_ROOT_CERTS;
        let mut system: Vec<CertificateDer<'static>> = public.iter().take(3).cloned().collect();
        assert!(besides_public(system.clone()).is_empty());
        // (One that is no certificate would keep every client from being made.)
        system.push(CertificateDer::from(vec![1, 2, 3]));
        assert!(besides_public(system).is_empty());
    }

    #[test]
    fn clients_can_be_made_with_this_pc_s_own() {
        assert!(client().build().is_ok());
        let mut builder = wreq::Client::builder();
        if let Some(store) = store() {
            builder = builder.tls_cert_store(store);
        }
        assert!(builder.build().is_ok());
    }
}
