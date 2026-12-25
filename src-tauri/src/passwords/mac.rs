//! What the password store needs from macOS: the file's key in the login
//! Keychain, "is this the owner?" (Touch ID or the login password), and a
//! clipboard that forgets.

use std::ffi::c_void;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{ns_string, NSError, NSString};
use zeroize::Zeroizing;

use super::generate;
use super::vault::Key;

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecClass: *const AnyObject;
    static kSecClassGenericPassword: *const AnyObject;
    static kSecAttrService: *const AnyObject;
    static kSecAttrAccount: *const AnyObject;
    static kSecAttrLabel: *const AnyObject;
    static kSecAttrDescription: *const AnyObject;
    static kSecValueData: *const AnyObject;
    static kSecReturnData: *const AnyObject;
    fn SecItemCopyMatching(query: *const c_void, result: *mut *mut AnyObject) -> i32;
    fn SecItemAdd(attributes: *const c_void, result: *mut *mut AnyObject) -> i32;
}

#[link(name = "LocalAuthentication", kind = "framework")]
extern "C" {}

/// The Keychain item's name. Development builds keep their own.
const SERVICE: &str = if cfg!(debug_assertions) {
    "Foxlite Dev Safe Storage"
} else {
    "Foxlite Safe Storage"
};

const NOT_FOUND: i32 = -25300; // errSecItemNotFound
const DUPLICATE: i32 = -25299; // errSecDuplicateItem

/// Why there is no key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// The Keychain has none.
    Missing,
    /// The owner said no, or the Keychain is locked (OSStatus).
    Refused(i32),
}

unsafe fn item() -> Retained<AnyObject> {
    let d: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), new];
    let service = NSString::from_str(SERVICE);
    let _: () = msg_send![&*d, setObject: kSecClassGenericPassword, forKey: kSecClass];
    let _: () = msg_send![&*d, setObject: &*service, forKey: kSecAttrService];
    let _: () = msg_send![&*d, setObject: ns_string!("Foxlite"), forKey: kSecAttrAccount];
    d
}

/// Read the key. macOS may ask the owner first (after an update of an app
/// without a Developer ID signature) and this waits for the answer — call
/// it off the main thread.
pub fn read_key() -> Result<Key, KeyError> {
    unsafe {
        let query = item();
        let yes: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithBool: true];
        let _: () = msg_send![&*query, setObject: &*yes, forKey: kSecReturnData];
        let mut out: *mut AnyObject = std::ptr::null_mut();
        let status = SecItemCopyMatching(Retained::as_ptr(&query).cast(), &mut out);
        // (+1 from "Copy")
        let data = Retained::from_raw(out);
        match (status, data) {
            (0, Some(data)) => {
                let len: usize = msg_send![&*data, length];
                let bytes: *const u8 = msg_send![&*data, bytes];
                if len != 32 || bytes.is_null() {
                    return Err(KeyError::Refused(0));
                }
                let mut key: Key = Zeroizing::new([0; 32]);
                key.copy_from_slice(std::slice::from_raw_parts(bytes, len));
                Ok(key)
            }
            (NOT_FOUND, _) => Err(KeyError::Missing),
            (status, _) => Err(KeyError::Refused(status)),
        }
    }
}

/// The key, made on first use. An existing one is never replaced.
pub fn read_or_make_key() -> Result<Key, KeyError> {
    match read_key() {
        Err(KeyError::Missing) => {}
        other => return other,
    }
    let mut key: Key = Zeroizing::new([0; 32]);
    generate::random(&mut *key).map_err(|_| KeyError::Refused(0))?;
    let status = unsafe {
        let attrs = item();
        let data: Retained<AnyObject> = msg_send![
            class!(NSData),
            dataWithBytes: key.as_ptr().cast::<c_void>(),
            length: key.len()
        ];
        let service = NSString::from_str(SERVICE);
        let kind = ns_string!("encryption key");
        let _: () = msg_send![&*attrs, setObject: &*data, forKey: kSecValueData];
        let _: () = msg_send![&*attrs, setObject: &*service, forKey: kSecAttrLabel];
        let _: () = msg_send![&*attrs, setObject: kind, forKey: kSecAttrDescription];
        SecItemAdd(Retained::as_ptr(&attrs).cast(), std::ptr::null_mut())
    };
    match status {
        0 => Ok(key),
        DUPLICATE => read_key(), // another Foxlite was quicker
        status => Err(KeyError::Refused(status)),
    }
}

/// Ask for Touch ID or the login password ("Foxlite is trying to
/// {reason}"). `done` runs on some thread.
pub fn confirm_owner(reason: &str, done: Box<dyn Fn(bool) + Send>) {
    const DEVICE_OWNER: isize = 2; // LAPolicyDeviceOwnerAuthentication
    const NO_PASSCODE: isize = -5; // LAErrorPasscodeNotSet
    unsafe {
        let context: Retained<AnyObject> = msg_send![class!(LAContext), new];
        let mut error: *mut NSError = std::ptr::null_mut();
        let can: bool = msg_send![&*context, canEvaluatePolicy: DEVICE_OWNER, error: &mut error];
        if !can {
            // A Mac without a login password has nothing to check.
            done(error.as_ref().is_some_and(|e| e.code() == NO_PASSCODE));
            return;
        }
        let keep = context.clone();
        let reply = RcBlock::new(move |ok: objc2::runtime::Bool, _error: *mut NSError| {
            let _ = &keep; // the sheet lives as long as its context
            done(ok.as_bool());
        });
        let _: () = msg_send![
            &*context,
            evaluatePolicy: DEVICE_OWNER,
            localizedReason: &*NSString::from_str(reason),
            reply: &*reply
        ];
    }
}

fn pasteboard() -> Option<Retained<AnyObject>> {
    unsafe { msg_send![class!(NSPasteboard), generalPasteboard] }
}

/// Put a password on this Mac's clipboard — not on the owner's other
/// devices', and marked so clipboard managers leave it alone. Returns the
/// clipboard's change count, for `clear_clipboard`.
pub fn copy_secret(text: &str) -> Option<isize> {
    let pb = pasteboard()?;
    unsafe {
        // NSPasteboardContentsCurrentHostOnly
        let _: isize = msg_send![&*pb, prepareForNewContentsWithOptions: 1usize];
        let _: bool = msg_send![
            &*pb,
            setString: &*NSString::from_str(text),
            forType: ns_string!("public.utf8-plain-text")
        ];
        let _: bool = msg_send![
            &*pb,
            setString: ns_string!(""),
            forType: ns_string!("org.nspasteboard.ConcealedType")
        ];
        Some(msg_send![&*pb, changeCount])
    }
}

/// Empty the clipboard if it still holds what `copy_secret` put there.
pub fn clear_clipboard(count: isize) {
    if let Some(pb) = pasteboard() {
        unsafe {
            let now: isize = msg_send![&*pb, changeCount];
            if now == count {
                let _: isize = msg_send![&*pb, clearContents];
            }
        }
    }
}
