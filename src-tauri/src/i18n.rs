//! UI language for backend messages: Portuguese or English, chosen by the frontend from the
//! system locale. The worker gets it as an argument, since pkexec clears the environment.

use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(false);

pub fn set(lang: &str) {
    ENGLISH.store(!lang.to_lowercase().starts_with("pt"), Ordering::Relaxed);
}

pub fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

pub fn code() -> &'static str {
    if english() { "en" } else { "pt" }
}

/// `tr!("pt {x}", "en {x}")`: a String in the current language. Same formatting rules as `format!`.
#[macro_export]
macro_rules! tr {
    ($pt:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if $crate::i18n::english() { format!($en $(, $arg)*) } else { format!($pt $(, $arg)*) }
    };
}
