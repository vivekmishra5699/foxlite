//! A page's certificate, in the window Windows has for that.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use serde_json::json;
use url::Url;
use windows::core::PCSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Security::Cryptography::UI::{
    CryptUIDlgViewCertificateW, CRYPTUI_DISABLE_ADDTOSTORE, CRYPTUI_VIEWCERTIFICATE_STRUCTW,
};
use windows::Win32::Security::Cryptography::{
    szOID_PKIX_KP_SERVER_AUTH, CertAddEncodedCertificateToStore, CertCloseStore,
    CertCreateCertificateContext, CertFreeCertificateContext, CertOpenStore, CERT_CONTEXT,
    CERT_OPEN_STORE_FLAGS, CERT_STORE_ADD_ALWAYS, CERT_STORE_PROV_MEMORY, HCERTSTORE,
    PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
};

use super::{after, cdp, in_background, top_window, view, View, Wide};

/// Show the certificate of the page in `v`, if it came with one.
pub fn show(v: &Rc<View>) -> bool {
    let Some(url) = Url::parse(&v.nav.page()).ok() else {
        return false;
    };
    if url.scheme() != "https" || v.nav.own().is_some() {
        return false;
    }
    // It comes with the state of the connection, which is told once when
    // asked for (`Network.getCertificate` only knows of loads since).
    let label = v.label.clone();
    ASKED.with(|a| a.borrow_mut().insert(label.clone(), url));
    let from = label.clone();
    cdp::on(v, STATE, move |state| came(&from, chain(state)));
    cdp::tell(v, "Security.enable", json!({}));
    after(NONE_COMES, move || came(&label, Vec::new()));
    true
}

const STATE: &str = "Security.visibleSecurityStateChanged";
const NONE_COMES: Duration = Duration::from_secs(2);

thread_local! {
    /// Views whose certificate the owner wants to see: of which page.
    static ASKED: RefCell<HashMap<String, Url>> = RefCell::new(HashMap::new());
}

/// The certificates of the page in `label`, or none.
fn came(label: &str, chain: Vec<Vec<u8>>) {
    let Some(url) = ASKED.with(|a| a.borrow_mut().remove(label)) else {
        return;
    };
    let Some(v) = view(label) else {
        return;
    };
    cdp::tell(&v, "Security.disable", json!({}));
    let host = url.host_str().unwrap_or_default().to_string();
    let here = Url::parse(&v.nav.page()).is_ok_and(|now| now.origin() == url.origin());
    crate::dbg_log!("certificate of {host}: a chain of {}", chain.len());
    if chain.is_empty() || !here {
        if let Some(app) = super::app() {
            crate::tabs::notice(app, &format!("No certificate to show for {host}"));
        }
        return;
    }
    // (Its window runs until it is closed.)
    let owner = top_window(&v).0 as isize;
    in_background(
        move || window(HWND(owner as *mut _), &host, &chain),
        |shown| {
            if !shown {
                crate::dbg_log!("the certificate's window didn't open");
            }
        },
    );
}

/// The site's own certificate and those that vouch for it, as they are sent.
fn chain(state: &serde_json::Value) -> Vec<Vec<u8>> {
    use base64::Engine;
    let said = &state["visibleSecurityState"]["certificateSecurityState"]["certificate"];
    let names = said.as_array().into_iter().flatten();
    names
        .filter_map(|n| {
            base64::engine::general_purpose::STANDARD
                .decode(n.as_str()?)
                .ok()
        })
        .collect()
}

fn window(owner: HWND, host: &str, chain: &[Vec<u8>]) -> bool {
    const DER: windows::Win32::Security::Cryptography::CERT_QUERY_ENCODING_TYPE =
        windows::Win32::Security::Cryptography::CERT_QUERY_ENCODING_TYPE(
            X509_ASN_ENCODING.0 | PKCS_7_ASN_ENCODING.0,
        );
    let _com = super::dialogs::Com::new();
    let Some((leaf, rest)) = chain.split_first() else {
        return false;
    };
    unsafe {
        let cert: *mut CERT_CONTEXT = CertCreateCertificateContext(DER, leaf);
        if cert.is_null() {
            return false;
        }
        // Those in between: Windows needn't have them.
        let store = CertOpenStore(
            CERT_STORE_PROV_MEMORY,
            DER,
            None,
            CERT_OPEN_STORE_FLAGS(0),
            None,
        );
        let stores: Vec<HCERTSTORE> = store.into_iter().collect();
        for (store, der) in stores.iter().flat_map(|s| rest.iter().map(move |d| (s, d))) {
            let _ = CertAddEncodedCertificateToStore(
                Some(*store),
                DER,
                der,
                CERT_STORE_ADD_ALWAYS,
                None,
            );
        }
        let title = Wide::new(&format!("Certificate of {host}"));
        let purpose = [PCSTR(szOID_PKIX_KP_SERVER_AUTH.0)];
        let view = CRYPTUI_VIEWCERTIFICATE_STRUCTW {
            dwSize: size_of::<CRYPTUI_VIEWCERTIFICATE_STRUCTW>() as u32,
            hwndParent: owner,
            dwFlags: CRYPTUI_DISABLE_ADDTOSTORE,
            szTitle: title.p(),
            pCertContext: cert,
            rgszPurposes: purpose.as_ptr(),
            cPurposes: 1,
            cStores: stores.len() as u32,
            rghStores: stores.as_ptr().cast_mut(),
            ..Default::default()
        };
        // (It says "false" too when it was only looked at.)
        let _ = CryptUIDlgViewCertificateW(&view, std::ptr::null_mut());
        let _ = CertFreeCertificateContext(Some(cert));
        for s in stores {
            let _ = CertCloseStore(Some(s), 0);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chain_is_read_in_its_order() {
        let said = json!({ "certificate": ["AQI=", "Aw==", "not base64!"] });
        let r = json!({ "visibleSecurityState": { "certificateSecurityState": said } });
        assert_eq!(chain(&r), [vec![1, 2], vec![3]]);
        assert!(chain(&json!({})).is_empty());
    }
}
