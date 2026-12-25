//! No password store on this platform yet: there is no key, so nothing is
//! ever saved.

use super::vault::{Key, KeyError, KeyId};

pub fn read_key(_id: &KeyId) -> Result<Key, KeyError> {
    Err(KeyError::Refused(0))
}
pub fn make_key(_id: &KeyId) -> Result<Key, KeyError> {
    Err(KeyError::Refused(0))
}
pub fn confirm_owner(_reason: &str, done: Box<dyn Fn(bool) + Send>) {
    done(false);
}
pub fn copy_secret(_text: &str) -> Option<isize> {
    None
}
pub fn clear_clipboard(_count: isize) {}
