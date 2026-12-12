//! The system clipboard (Slint only has one inside its text fields).
//!
//! On Linux the copying app owns the clipboard content until someone else
//! copies, so the `arboard` handle lives as long as the UI thread.

use std::cell::RefCell;

thread_local! {
    static CLIPBOARD: RefCell<Option<arboard::Clipboard>> = const { RefCell::new(None) };
}

pub fn copy(text: &str) -> Result<(), String> {
    CLIPBOARD.with(|clipboard| {
        let mut clipboard = clipboard.borrow_mut();
        if clipboard.is_none() {
            *clipboard = Some(arboard::Clipboard::new().map_err(|e| e.to_string())?);
        }
        clipboard.as_mut().map_or(Ok(()), |c| {
            c.set_text(text.to_owned()).map_err(|e| e.to_string())
        })
    })
}
